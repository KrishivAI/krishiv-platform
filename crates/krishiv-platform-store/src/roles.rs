// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The five database roles (the note's rule 1.1.2) and the SQL that makes them.
//!
//! Roles belong to the Postgres cluster, not to one database, so a migration cannot make them on a managed
//! Postgres where the migration owner has no `CREATEROLE`. [`BOOTSTRAP_SQL`] is run once by the install's
//! database admin (`platformd` prints it; the chart's and the compose file's set-up run it), then each role is given
//! a password or a certificate outside this crate. The first migration refuses to run when a role is missing.

/// One of the five database roles.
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
}

impl Role {
    /// Every role, in a fixed order.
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
        }
    }
}

/// Makes the five roles if they do not exist; changes nothing on a role that exists. Every role can log in and
/// none is a superuser, bypasses row security, or may create databases or roles. Passwords are not set here.
pub const BOOTSTRAP_SQL: &str = include_str!("bootstrap_roles.sql");

/// What the five roles must not be: the attribute and membership checks that `migrate`, the first migration and
/// the catalog check share. `BOOTSTRAP_SQL` changes nothing on a role that exists, so a role made earlier by hand
/// or by a provider's console may be any of these.
///
/// One line per fault, `<role>: <what>`; empty means the five are as the bootstrap makes them. A role that does not
/// exist has no line here (the missing-role check names it).
///
/// # Errors
/// The database refused the catalog read.
pub async fn role_faults(conn: &mut sqlx::PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(ROLE_FAULTS_SQL)
        .bind(Role::ALL.map(Role::name).to_vec())
        .fetch_all(conn)
        .await
}

/// The query of [`role_faults`]: `$1` is the five names.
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

#[cfg(test)]
mod tests {
    use super::{BOOTSTRAP_SQL, Role};

    #[test]
    fn every_role_is_in_the_bootstrap_and_named_once() {
        let mut names: Vec<&str> = Role::ALL.iter().map(|r| r.name()).collect();
        for name in &names {
            assert!(
                BOOTSTRAP_SQL.contains(&format!("'{name}'")),
                "{name} missing from the bootstrap"
            );
        }
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Role::ALL.len());
    }
}
