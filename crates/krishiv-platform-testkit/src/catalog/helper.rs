// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the catalog check reads of the grants and policies of tables.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{PgConnection, Row};

/// Table- and column-level privileges of every role but the owner on each of `oids`; `PUBLIC` by that name.
pub(super) async fn grants(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, BTreeSet<(String, String)>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.oid::bigint AS oid, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
                a.privilege_type::text || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
                    AS privilege \
         FROM pg_class c, aclexplode(c.relacl) a \
         WHERE c.oid = ANY ($1::bigint[]::oid[]) AND a.grantee <> c.relowner \
         UNION ALL \
         SELECT c.oid::bigint, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END, \
                a.privilege_type::text || ' (' || t.attname::text || ')' \
                    || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
         FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid, aclexplode(t.attacl) a \
         WHERE t.attrelid = ANY ($1::bigint[]::oid[]) AND t.attacl IS NOT NULL AND a.grantee <> c.relowner",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, BTreeSet<(String, String)>> = BTreeMap::new();
    for r in &rows {
        let held = out.entry(r.try_get("oid")?).or_default();
        held.insert((r.try_get("role")?, r.try_get("privilege")?));
    }
    Ok(out)
}

/// Name, command, permissive or restrictive, roles, `USING` and `WITH CHECK`.
pub(super) type Policy = (String, String, bool, String, String, String);

/// The policies of each of `oids`, by name, as Postgres writes them.
pub(super) async fn policies(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, Vec<Policy>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT polrelid::bigint AS oid, polname::text AS name, polcmd::text AS cmd, polpermissive AS permissive, \
                ARRAY(SELECT rolname::text FROM pg_roles WHERE oid = ANY (polroles) ORDER BY 1) AS roles, \
                coalesce(pg_get_expr(polqual, polrelid), '') AS qual, \
                coalesce(pg_get_expr(polwithcheck, polrelid), '') AS chk \
         FROM pg_policy WHERE polrelid = ANY ($1::bigint[]::oid[]) ORDER BY 2",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, Vec<Policy>> = BTreeMap::new();
    for p in &rows {
        let roles: Vec<String> = p.try_get("roles")?;
        out.entry(p.try_get("oid")?).or_default().push((
            p.try_get("name")?,
            p.try_get("cmd")?,
            p.try_get("permissive")?,
            roles.join(","),
            p.try_get("qual")?,
            p.try_get("chk")?,
        ));
    }
    Ok(out)
}

/// One table's policies, with its tenancy column written as `<org>` where a policy compares it.
pub(super) fn policies_of(
    all: &BTreeMap<i64, Vec<Policy>>,
    oid: i64,
    org_col: &str,
) -> Vec<Policy> {
    let org = format!("({org_col} = ");
    all.get(&oid)
        .into_iter()
        .flatten()
        .cloned()
        .map(|mut p| {
            p.4 = p.4.replace(&org, "(<org> = ");
            p.5 = p.5.replace(&org, "(<org> = ");
            p
        })
        .collect()
}
