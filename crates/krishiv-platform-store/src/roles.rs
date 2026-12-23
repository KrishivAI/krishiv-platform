// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The five database roles (the note's rule 1.1.2), the optional backup role, and the SQL that makes them.
//!
//! Roles belong to the Postgres cluster, not to one database, so a migration cannot make them on a managed
//! Postgres where the migration owner has no `CREATEROLE`. [`BOOTSTRAP_SQL`] is run once by the install's
//! database admin (`platformd` prints it; the chart's and the compose file's set-up run it), then each role is given
//! a password or a certificate outside this crate. The first migration refuses to run when a role is missing.

/// One of the five database roles, or the backup role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Owns every table and function; runs the migrations; no pool of a request or a loop uses it.
    Owner,
    /// The application role: every request's transaction; owns nothing and cannot bypass the policies.
    App,
    /// The cross-organization role: the scheduler's loops, the relay's reading and delivering, housekeeping.
    CrossOrg,
    /// Makes and drops records partitions, only through the migration owner's definer functions; owns nothing.
    Housekeeping,
    /// The relay's position role: the stamping step only.
    Position,
    /// Reads every row of every table for a backup, and writes nothing. The one role that bypasses row security:
    /// a dump under a policy would leave rows out without an error. Only the backup worker holds its password; no
    /// pool of `serve` uses it. A cluster may not have it (the database admin may lack the right to make it), and
    /// then backups are not set up.
    Backup,
}

impl Role {
    /// The five roles an install cannot run without, in a fixed order; [`Role::Backup`] is not one of them.
    pub const ALL: [Role; 5] = [
        Role::Owner,
        Role::App,
        Role::CrossOrg,
        Role::Housekeeping,
        Role::Position,
    ];

    /// The role's name in Postgres.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Role::Owner => "krishiv_platform_owner",
            Role::App => "krishiv_platform_app",
            Role::CrossOrg => "krishiv_platform_xorg",
            Role::Housekeeping => "krishiv_platform_housekeeping",
            Role::Position => "krishiv_platform_position",
            Role::Backup => "krishiv_platform_backup",
        }
    }
}

/// Makes the five roles if they do not exist; changes nothing on a role that exists. Each of the five can log in and
/// none is a superuser, bypasses row security, or may create databases or roles. Passwords are not set here.
///
/// It also makes [`Role::Backup`] if it does not exist, with `BYPASSRLS` and `pg_read_all_data`. An admin that may
/// not give those gets a notice and the five roles; the backup role is then absent, never half made. It is made
/// without a login, because its membership also reads the password hashes of every role of the cluster: setting
/// backups up gives it the login and the password together.
pub const BOOTSTRAP_SQL: &str = include_str!("bootstrap_roles.sql");

/// What the roles must not be: the attribute and membership checks that `migrate`, the first migration and
/// the catalog check share. `BOOTSTRAP_SQL` changes nothing on a role that exists, so a role made earlier by hand
/// or by a provider's console may be any of these.
///
/// One line per fault, `<role>: <what>`; empty means the roles are as the bootstrap makes them. A role that does not
/// exist has no line here (the missing-role check names one of the five; the backup role may be absent).
///
/// The backup role has its own rule: it must bypass row security and be a member of `pg_read_all_data` alone,
/// inheriting it and not able to grant it on. It owns nothing and may write to no table of the connection's database.
///
/// # Errors
/// The database refused the catalog read.
pub async fn role_faults(conn: &mut sqlx::PgConnection) -> Result<Vec<String>, sqlx::Error> {
    let mut faults: Vec<String> = sqlx::query_scalar(ROLE_FAULTS_SQL)
        .bind(Role::ALL.map(Role::name).to_vec())
        .fetch_all(&mut *conn)
        .await?;
    faults.extend(
        sqlx::query_scalar::<_, String>(BACKUP_ROLE_FAULTS_SQL)
            .bind(Role::Backup.name())
            .fetch_all(conn)
            .await?,
    );
    Ok(faults)
}

/// The five roles' query of [`role_faults`]: `$1` is their names.
const ROLE_FAULTS_SQL: &str = "\
    SELECT r.rolname::text || ': ' || f.fault FROM pg_roles r \
    CROSS JOIN LATERAL (VALUES \
        (r.rolsuper, 'a superuser'), \
        (r.rolbypassrls, 'bypasses row security'), \
        (r.rolcreaterole, 'may create roles'), \
        (r.rolcreatedb, 'may create databases'), \
        (r.rolreplication, 'a replication role'), \
        (EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid), 'a member of another role') \
    ) AS f(bad, fault) \
    WHERE r.rolname = ANY ($1) AND f.bad ORDER BY 1";

/// The backup role's query of [`role_faults`]: `$1` is its name.
const BACKUP_ROLE_FAULTS_SQL: &str = "\
    SELECT r.rolname::text || ': ' || f.fault FROM pg_roles r \
    CROSS JOIN LATERAL (VALUES \
        (r.rolsuper, 'a superuser'), \
        (NOT r.rolbypassrls, 'does not bypass row security'), \
        (r.rolcreaterole, 'may create roles'), \
        (r.rolcreatedb, 'may create databases'), \
        (r.rolreplication, 'a replication role'), \
        (NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid AND m.inherit_option \
            AND m.roleid = 'pg_read_all_data'::regrole), 'does not inherit pg_read_all_data'), \
        (EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid AND m.admin_option \
            AND m.roleid = 'pg_read_all_data'::regrole), 'may grant pg_read_all_data'), \
        (EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid \
            AND m.roleid <> 'pg_read_all_data'::regrole), 'a member of a role other than pg_read_all_data'), \
        (EXISTS (SELECT 1 FROM pg_shdepend d WHERE d.refclassid = 'pg_authid'::regclass \
            AND d.refobjid = r.oid AND d.deptype = 'o'), 'owns objects'), \
        (NOT r.rolsuper AND EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
            WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' AND CASE \
            WHEN c.relkind = 'S' THEN has_sequence_privilege(r.oid, c.oid, 'USAGE, UPDATE') \
            WHEN c.relkind IN ('r', 'p', 'v', 'm', 'f') THEN has_table_privilege(r.oid, c.oid, \
                'DELETE, TRUNCATE') OR has_any_column_privilege(r.oid, c.oid, 'INSERT, UPDATE') \
            ELSE false END), 'may write to a table or a sequence') \
    ) AS f(bad, fault) \
    WHERE r.rolname = $1 AND f.bad ORDER BY 1";

#[cfg(test)]
mod tests {
    use super::{BOOTSTRAP_SQL, Role};

    #[test]
    fn every_role_is_in_the_bootstrap_and_named_once() {
        let mut names: Vec<&str> = Role::ALL.iter().map(|r| r.name()).collect();
        names.push(Role::Backup.name());
        for name in &names {
            assert!(
                BOOTSTRAP_SQL.contains(&format!("'{name}'")),
                "{name} missing from the bootstrap"
            );
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Role::ALL.len() + 1);
    }
}
