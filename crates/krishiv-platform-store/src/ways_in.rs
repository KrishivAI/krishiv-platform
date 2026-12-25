// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether people have a way to sign in under the organization's `sign_in.methods` (the identity specification,
//! section 6a rules 1a and 3), for the two changes that must keep one for every active organization admin: the
//! setting's own `PUT` (identity) and a new `org_admin` binding (access). Those crates do not depend on each other,
//! so the locks and the query they share are here.
//!
//! **The locks.** Each change first takes the organization's advisory lock `ways_in`, which it holds until its
//! transaction ends, so whichever of the two waits sees the other's commit in its next statement: a grant reads the
//! new setting, and a change of the setting counts the new admin. Then come the provider rows, and the credential
//! rows of those counted, in id order; a grant takes the person's row before the credentials, as a reset does.
//! A grant locks the credentials `FOR KEY SHARE`: that holds off a delete and not a sign-in, which writes
//! `last_used_at` and then the person's row, the other way round.
//!
//! **A way in** is a passkey, or a password with a one-time code, or a password inside the enrolment window
//! (`password_and_second_step`); a passkey (`passkey_only`); a subject of an enabled provider (`oidc_only`).

use sqlx::PgConnection;
use uuid::Uuid;

/// The class of `409` when a change would leave an organization admin with no way in (rule 1a).
pub const ADMINS_WOULD_LOSE_ACCESS: &str = "KRISHIV_ADMINS_WOULD_LOSE_ACCESS";

/// `sign_in.methods` where an organization has not set it.
pub const DEFAULT_METHODS: &str = "password_and_second_step";

/// The organization's `sign_in.methods`, [`DEFAULT_METHODS`] when it is not set.
///
/// # Errors
/// The database failed.
pub async fn methods(conn: &mut PgConnection, org_id: Uuid) -> Result<String, sqlx::Error> {
    let set: Option<String> = sqlx::query_scalar(
        "SELECT value::jsonb #>> '{}' FROM org_settings WHERE org_id = $1 AND key = 'sign_in.methods'",
    )
    .bind(org_id)
    .fetch_optional(conn)
    .await?;
    Ok(set.unwrap_or_else(|| DEFAULT_METHODS.to_owned()))
}

/// The advisory lock, then the organization's provider rows.
async fn lock_organization(conn: &mut PgConnection, org_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('ways_in:' || $1::text, 0))")
        .bind(org_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("SELECT id FROM oidc_providers WHERE org_id = $1 ORDER BY id FOR UPDATE")
        .bind(org_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Locks what [`without`] counts for the organization's admins, until the transaction ends (module doc).
///
/// # Errors
/// The database failed.
pub async fn lock_admins(conn: &mut PgConnection, org_id: Uuid) -> Result<(), sqlx::Error> {
    lock_organization(conn, org_id).await?;
    sqlx::query(
        "SELECT c.id FROM credentials c \
         WHERE c.org_id = $1 \
           AND EXISTS (SELECT 1 FROM org_role_bindings b \
                       WHERE b.org_id = c.org_id AND b.principal_id = c.principal_id AND b.role = 'org_admin') \
         ORDER BY c.id FOR UPDATE OF c",
    )
    .bind(org_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Locks what [`without`] counts for `person`, until the transaction ends (module doc), and gives the person's state
/// under the lock; `None` when the organization has no such principal.
///
/// # Errors
/// The database failed.
pub async fn lock_person(
    conn: &mut PgConnection,
    org_id: Uuid,
    person: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    lock_organization(conn, org_id).await?;
    let state = sqlx::query_scalar(
        "SELECT state FROM principals WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE",
    )
    .bind(org_id)
    .bind(person)
    .fetch_optional(&mut *conn)
    .await?;
    sqlx::query(
        "SELECT id FROM credentials WHERE org_id = $1 AND principal_id = $2 ORDER BY id FOR KEY SHARE",
    )
    .bind(org_id)
    .bind(person)
    .execute(conn)
    .await?;
    Ok(state)
}

/// The active people, `(id, name)` by name, with no way in under `methods`: of the organization's admins, or
/// `person` alone when one is given, admin or not. The caller holds the locks of [`lock_admins`] or [`lock_person`].
///
/// # Errors
/// The database failed.
pub async fn without(
    conn: &mut PgConnection,
    org_id: Uuid,
    methods: &str,
    person: Option<Uuid>,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, p.name FROM principals p \
         CROSS JOIN LATERAL ( \
             SELECT bool_or(c.kind = 'passkey') IS TRUE AS passkey, \
                    bool_or(c.kind = 'password') IS TRUE AS password, \
                    bool_or(c.kind = 'totp') IS TRUE AS totp, \
                    EXISTS (SELECT 1 FROM oidc_subjects o JOIN oidc_providers v \
                              ON v.org_id = o.org_id AND v.issuer = o.issuer AND v.enabled \
                            WHERE o.org_id = p.org_id AND o.principal_id = p.id) AS oidc \
             FROM credentials c WHERE c.org_id = p.org_id AND c.principal_id = p.id) has \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' \
           AND CASE WHEN $3::uuid IS NULL \
                    THEN EXISTS (SELECT 1 FROM org_role_bindings b \
                                 WHERE b.org_id = p.org_id AND b.principal_id = p.id AND b.role = 'org_admin') \
                    ELSE p.id = $3 END \
           AND (CASE $2 \
                        WHEN 'passkey_only' THEN has.passkey \
                        WHEN 'oidc_only' THEN has.oidc \
                        ELSE has.passkey OR (has.password AND has.totp) \
                             OR (has.password AND p.enrol_until > clock_timestamp()) \
                    END) IS NOT TRUE \
         ORDER BY p.name_key, p.id",
    )
    .bind(org_id)
    .bind(methods)
    .bind(person)
    .fetch_all(conn)
    .await
}

/// How many names the sentence of a change that locks admins out holds; `details.admins` has them all.
const NAMED_ADMINS: usize = 3;

/// The sentence of a refused change that would lock the named admins out:
/// "2 organization admins could no longer sign in: Asha, Ravi."
#[must_use]
pub fn locked_out<'a>(names: impl ExactSizeIterator<Item = &'a str>) -> String {
    let count = names.len();
    let named = names.take(NAMED_ADMINS).collect::<Vec<_>>().join(", ");
    let more = match count.saturating_sub(NAMED_ADMINS) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let unit = if count == 1 { "admin" } else { "admins" };
    format!("{count} organization {unit} could no longer sign in: {named}{more}.")
}

#[cfg(test)]
mod tests {
    use super::locked_out;

    #[test]
    fn a_change_that_locks_admins_out_names_the_first_three() {
        assert_eq!(
            locked_out(["Asha"].into_iter()),
            "1 organization admin could no longer sign in: Asha."
        );
        assert_eq!(
            locked_out(["Asha", "Ravi", "Dana", "Lee", "Kim"].into_iter()),
            "5 organization admins could no longer sign in: Asha, Ravi, Dana and 2 more."
        );
    }
}
