// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether people have a way to sign in under the organization's `sign_in.methods` (the identity specification,
//! section 6a rules 1a and 3), for the changes that must keep one for every active organization admin: the setting's
//! own `PUT` and a provider's disable or delete (identity), and a new `org_admin` binding (access). Those crates do not
//! depend on each other, so the locks and the query they share are here.
//!
//! **The locks.** Each change first takes the organization's advisory lock `ways_in`, which it holds until its
//! transaction ends, so whichever of two waits sees the other's commit in its next statement: a grant and a provider's
//! disable read the new setting, and a change of the setting counts the new admin. The provider rows alone would not do:
//! a provider added after they were locked is in nobody's locks and yet counts as a way in. They come next, both by
//! [`lock_providers`], and then the credential rows of those counted, in id order; a grant takes the person's row
//! before the credentials, as a reset does. A grant locks the credentials `FOR KEY SHARE`: that holds off a delete
//! and not a sign-in, which writes `last_used_at` and then the person's row, the other way round.
//!
//! **A way in** is a passkey, or a password with a one-time code, or a password inside the enrolment window
//! (`password_and_second_step`, where a passkey or a code counts only if `sign_in.second_steps` allows it); a passkey
//! (`passkey_only`); a subject of an enabled provider (`oidc_only`), of OIDC or of an added sign-in method this
//! program has: the view `enabled_sign_in_providers` has them all.

use sqlx::PgConnection;
use uuid::Uuid;

/// The class of `409` when a change would leave an organization admin with no way in (rule 1a).
pub const ADMINS_WOULD_LOSE_ACCESS: &str = "KRISHIV_ADMINS_WOULD_LOSE_ACCESS";

/// `sign_in.methods` where an organization has not set it.
pub const DEFAULT_METHODS: &str = "password_and_second_step";

/// The key of the second-step methods an organization allows.
pub const SECOND_STEPS_KEY: &str = "sign_in.second_steps";

/// The class of the refusal of a second step the organization does not allow.
pub const SECOND_STEP_NOT_ALLOWED: &str = "KRISHIV_SECOND_STEP_NOT_ALLOWED";

/// The second steps an organization can allow, and the default of `sign_in.second_steps`: all of them.
pub const SECOND_STEPS: [&str; 3] = ["passkey", "totp", "recovery"];

/// Which second steps a person of the organization may enrol and use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    /// Passkeys.
    pub passkey: bool,
    /// The authenticator app's one-time codes.
    pub totp: bool,
    /// Recovery codes.
    pub recovery: bool,
}

/// The second steps the organization allows: `sign_in.second_steps` under `password_and_second_step`, and all of
/// them when it is not set or under another method, where the setting means nothing.
///
/// # Errors
/// The database failed.
pub async fn allowed(conn: &mut PgConnection, org_id: Uuid) -> Result<Allowed, sqlx::Error> {
    Ok(policy(conn, org_id).await?.1)
}

/// [`methods`] and [`allowed`] in one statement, for a decision that needs both: a change to the settings between
/// two reads must not mix the old method with the new one.
///
/// # Errors
/// The database failed.
pub async fn policy(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> Result<(String, Allowed), sqlx::Error> {
    let (set, passkey, totp, recovery): (Option<String>, Option<bool>, Option<bool>, Option<bool>) =
        sqlx::query_as(
            "SELECT m.value::jsonb #>> '{}', s.value::jsonb ? 'passkey', s.value::jsonb ? 'totp', \
                s.value::jsonb ? 'recovery' \
         FROM (SELECT) one \
         LEFT JOIN org_settings m ON m.org_id = $1 AND m.key = 'sign_in.methods' \
         LEFT JOIN org_settings s ON s.org_id = $1 AND s.key = 'sign_in.second_steps'",
        )
        .bind(org_id)
        .fetch_one(conn)
        .await?;
    let method = set.unwrap_or_else(|| DEFAULT_METHODS.to_owned());
    let listed = method == DEFAULT_METHODS;
    let step = |value: Option<bool>| !listed || value.unwrap_or(true);
    let allowed = Allowed {
        passkey: step(passkey),
        totp: step(totp),
        recovery: step(recovery),
    };
    Ok((method, allowed))
}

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

/// Whether `name` can name an added sign-in method: 1 to 31 lower-case letters, digits and `_`, a letter first. `oidc`
/// is built in, and `http` and `https` begin the issuers of OIDC in `oidc_subjects`, where another method's issuer
/// begins with the method's name.
#[must_use]
pub fn valid_method(name: &str) -> bool {
    name.len() <= 31
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !matches!(name, "oidc" | "http" | "https")
}

/// Takes the organization's advisory lock (module doc), then every provider row, until the transaction ends: OIDC's
/// first and each table in id order, so two changes wait rather than deadlock, and cannot each leave the other's
/// provider the last.
///
/// # Errors
/// The database failed.
pub async fn lock_providers(conn: &mut PgConnection, org_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('ways_in:' || $1::text, 0))")
        .bind(org_id)
        .execute(&mut *conn)
        .await?;
    for lock in [
        "SELECT id FROM oidc_providers WHERE org_id = $1 ORDER BY id FOR UPDATE",
        "SELECT id FROM sign_in_providers WHERE org_id = $1 ORDER BY id FOR UPDATE",
    ] {
        sqlx::query(lock).bind(org_id).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Locks what [`without`] counts for the organization's admins, until the transaction ends (module doc).
///
/// # Errors
/// The database failed.
pub async fn lock_admins(conn: &mut PgConnection, org_id: Uuid) -> Result<(), sqlx::Error> {
    lock_providers(conn, org_id).await?;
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
    lock_providers(conn, org_id).await?;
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
    query(conn, org_id, methods, None, person).await
}

/// The organization's admins with no way in if `steps`, the JSON array of a new `sign_in.second_steps`, were
/// stored. The caller holds the locks of [`lock_admins`].
///
/// # Errors
/// The database failed.
pub async fn admins_without_allowing(
    conn: &mut PgConnection,
    org_id: Uuid,
    steps: &str,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let methods = methods(conn, org_id).await?;
    query(conn, org_id, &methods, Some(steps), None).await
}

async fn query(
    conn: &mut PgConnection,
    org_id: Uuid,
    methods: &str,
    steps: Option<&str>,
    person: Option<Uuid>,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, p.name FROM principals p \
         CROSS JOIN LATERAL ( \
             SELECT bool_or(c.kind = 'passkey') IS TRUE AS passkey, \
                    bool_or(c.kind = 'password') IS TRUE AS password, \
                    bool_or(c.kind = 'totp') IS TRUE AS totp, \
                    EXISTS (SELECT 1 FROM oidc_subjects o JOIN enabled_sign_in_providers v \
                              ON v.org_id = o.org_id AND v.subject_issuer = o.issuer \
                            WHERE o.org_id = p.org_id AND o.principal_id = p.id) AS oidc \
             FROM credentials c WHERE c.org_id = p.org_id AND c.principal_id = p.id) has \
         CROSS JOIN ( \
             SELECT coalesce($4::jsonb, \
                        (SELECT value::jsonb FROM org_settings \
                         WHERE org_id = $1 AND key = 'sign_in.second_steps'), \
                        '[\"passkey\", \"totp\", \"recovery\"]'::jsonb) AS steps) allow \
         WHERE p.org_id = $1 AND p.kind = 'person' AND p.state = 'active' \
           AND CASE WHEN $3::uuid IS NULL \
                    THEN EXISTS (SELECT 1 FROM org_role_bindings b \
                                 WHERE b.org_id = p.org_id AND b.principal_id = p.id AND b.role = 'org_admin') \
                    ELSE p.id = $3 END \
           AND (CASE $2 \
                        WHEN 'passkey_only' THEN has.passkey \
                        WHEN 'oidc_only' THEN has.oidc \
                        ELSE (has.passkey AND allow.steps ? 'passkey') \
                             OR (has.password AND has.totp AND allow.steps ? 'totp') \
                             OR (has.password AND p.enrol_until > clock_timestamp()) \
                    END) IS NOT TRUE \
         ORDER BY p.name_key, p.id",
    )
    .bind(org_id)
    .bind(methods)
    .bind(person)
    .bind(steps)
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
    use super::{locked_out, valid_method};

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

    #[test]
    fn a_method_name_is_a_short_word_that_begins_no_oidc_issuer() {
        for good in ["a", "ldap", "my_method2", &"a".repeat(31)] {
            assert!(valid_method(good), "{good}");
        }
        for bad in [
            "",
            "oidc",
            "http",
            "https",
            "Ldap",
            "2fa",
            "_a",
            "a-b",
            "a,b",
            "a:b",
            "a b",
            "é",
            &"a".repeat(32),
        ] {
            assert!(!valid_method(bad), "{bad}");
        }
    }
}
