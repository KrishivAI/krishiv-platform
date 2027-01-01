// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The script for the source's admin. We never run it.
//!
//! It is one transaction: it does all of its work or none. The admin chooses the password. Its place in the script is
//! not valid SQL, so a script run as it stands changes nothing, rather than making a role with a password we printed.
//!
//! Publishing a table without a replica identity makes the customer's own `UPDATE` and `DELETE` fail. The admin may
//! run the script before any check of ours, so it looks for such a table itself and stops.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::facts::NO_IDENTITY;
use crate::{Ownership, Service, Setup, TableName};

/// What stands where the admin's password goes.
pub const PASSWORD_PLACE: &str = "<a password in single quotes>";

/// The whole script for a new stream. `new_role` is false when the role was made for an earlier stream.
#[must_use]
pub fn setup(setup: &Setup, new_role: bool) -> String {
    let role = setup.role.quoted();
    let mut out = String::from("BEGIN;\n");
    if new_role {
        let _ = match setup.service {
            Service::AmazonRds => writeln!(
                out,
                "CREATE ROLE {role} LOGIN PASSWORD {PASSWORD_PLACE};\nGRANT rds_replication TO {role};"
            ),
            Service::SelfManaged | Service::Other => writeln!(
                out,
                "CREATE ROLE {role} LOGIN REPLICATION PASSWORD {PASSWORD_PLACE};"
            ),
        };
    }
    grants(&mut out, setup, setup.tables());
    match &setup.ownership {
        Ownership::Provided => {
            identity_guard(&mut out, setup.tables());
            let _ = writeln!(
                out,
                "CREATE PUBLICATION {} FOR TABLE {} WITH (publish_via_partition_root = true);",
                setup.publication.quoted(),
                list(setup.tables())
            );
        }
        Ownership::Managed { database } => {
            let _ = writeln!(
                out,
                "GRANT CREATE ON DATABASE {} TO {role};\n\
                 -- {role} must also own every table above, or be a member of the role that owns it.",
                database.quoted()
            );
        }
    }
    out.push_str("COMMIT;\n");
    out
}

/// What the admin runs, as the owner of the publication and the tables, to add tables to a publication they made. The
/// stream waits until it is done.
#[must_use]
pub fn add_tables(setup: &Setup, tables: &[TableName]) -> String {
    if tables.is_empty() {
        return String::new();
    }
    let mut out = String::from("BEGIN;\n");
    grants(&mut out, setup, tables);
    identity_guard(&mut out, tables);
    let _ = writeln!(
        out,
        "ALTER PUBLICATION {} ADD TABLE {};\nCOMMIT;",
        setup.publication.quoted(),
        list(tables)
    );
    out
}

fn grants(out: &mut String, setup: &Setup, tables: &[TableName]) {
    let role = setup.role.quoted();
    let schemas: BTreeSet<String> = tables.iter().map(|t| t.schema.quoted()).collect();
    let schemas: Vec<String> = schemas.into_iter().collect();
    let _ = writeln!(
        out,
        "GRANT USAGE ON SCHEMA {} TO {role};\nGRANT SELECT ON {} TO {role};",
        schemas.join(", "),
        list(tables)
    );
}

fn list(tables: &[TableName]) -> String {
    let names: Vec<String> = tables.iter().map(TableName::quoted).collect();
    names.join(", ")
}

fn identity_guard(out: &mut String, tables: &[TableName]) {
    let pairs: Vec<String> = tables
        .iter()
        .map(|t| format!("({}, {})", t.schema.literal(), t.table.literal()))
        .collect();
    let pairs = pairs.join(", ");
    // A name may hold any text, the end of our block included.
    let mut tag = String::from("$krishiv$");
    while pairs.contains(&tag) {
        tag.insert(1, '_');
    }
    let _ = writeln!(
        out,
        "-- Stops if publishing a table would make your own UPDATE and DELETE on it fail.
DO {tag}
DECLARE missing text;
BEGIN
  SELECT pg_catalog.string_agg(pg_catalog.format('%I.%I', n.nspname, c.relname), ', ') INTO missing
    FROM (VALUES {pairs}) AS w(nsp, rel)
    JOIN pg_catalog.pg_namespace n ON n.nspname = w.nsp
    JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = w.rel
    WHERE {NO_IDENTITY};
  IF missing IS NOT NULL THEN
    RAISE EXCEPTION 'no primary key or replica identity: %', missing;
  END IF;
END {tag};"
    );
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;
    use crate::Identifier;

    fn stream(tables: Vec<TableName>) -> Result<Setup, Box<dyn Error>> {
        Ok(Setup::new(
            Identifier::new("cdc")?,
            Identifier::new("sales")?,
            tables,
        )?)
    }

    #[test]
    fn the_role_is_made_once_and_as_the_service_wants_it() -> Result<(), Box<dyn Error>> {
        let mut stream = stream(vec![TableName::new("public", "orders")?])?;
        assert!(setup(&stream, true).contains("LOGIN REPLICATION PASSWORD <a password"));
        assert!(!setup(&stream, false).contains("CREATE ROLE"));
        stream.service = Service::AmazonRds;
        let rds = setup(&stream, true);
        assert!(rds.contains("GRANT rds_replication TO \"cdc\";"));
        assert!(!rds.contains("LOGIN REPLICATION"), "RDS refuses it");
        Ok(())
    }

    #[test]
    fn a_managed_publication_is_left_to_the_engine() -> Result<(), Box<dyn Error>> {
        let mut stream = stream(vec![TableName::new("public", "orders")?])?;
        stream.ownership = Ownership::Managed {
            database: Identifier::new("shop")?,
        };
        let script = setup(&stream, true);
        assert!(script.contains("GRANT CREATE ON DATABASE \"shop\" TO \"cdc\";"));
        assert!(!script.contains("CREATE PUBLICATION"));
        Ok(())
    }

    #[test]
    fn only_the_added_tables_are_granted_and_published() -> Result<(), Box<dyn Error>> {
        let added = [
            TableName::new("shop", "items")?,
            TableName::new("archive", "items")?,
            TableName::new("shop", "returns")?,
        ];
        let mut all = vec![TableName::new("public", "orders")?];
        all.extend(added.clone());
        let stream = stream(all)?;
        let script = add_tables(&stream, &added);
        let tables = r#""shop"."items", "archive"."items", "shop"."returns""#;
        assert!(script.starts_with("BEGIN;\n"));
        assert!(script.contains(r#"GRANT USAGE ON SCHEMA "archive", "shop" TO "cdc";"#));
        assert!(script.contains(&format!("GRANT SELECT ON {tables} TO \"cdc\";")));
        assert!(script.ends_with(&format!(
            "ALTER PUBLICATION \"sales\" ADD TABLE {tables};\nCOMMIT;\n"
        )));
        assert!(!script.contains("orders"));
        // The guard comes before the change it guards.
        let at = |text: &str| script.find(text).ok_or_else(|| text.to_owned());
        assert!(at("RAISE EXCEPTION")? < at("ALTER PUBLICATION")?);
        assert_eq!(add_tables(&stream, &[]), "");
        Ok(())
    }

    #[test]
    fn a_name_cannot_end_the_guard() -> Result<(), Box<dyn Error>> {
        let stream = stream(vec![TableName::new("public", "x$krishiv$; DROP TABLE y")?])?;
        let script = setup(&stream, false);
        assert!(script.contains("DO $_krishiv$\n"));
        assert_eq!(script.matches("$_krishiv$").count(), 2);
        Ok(())
    }
}
