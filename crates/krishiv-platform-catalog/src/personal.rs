// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Personal schemas (`catalog.md` section 4.2): each person of a workspace gets `users.<name>`, owned by them, with
//! the volume `files`.
//!
//! [`PersonalSchemas`] makes it in the transaction that adds a person as a member. [`Backfill`] makes what is
//! missing for those who reached the workspace another way (its creator, a member of a member team) and for members
//! added before the `users` catalog was made. Both make nothing while the workspace has no `users` catalog, and
//! nothing twice; a member who leaves keeps the schema.

use std::collections::BTreeSet;
use std::time::Duration;

use krishiv_platform_api::member_step::{Joined, MemberStep};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, has_id_form};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::iceberg::address::CatalogRef;
use crate::iceberg::error::IcebergError;
use crate::iceberg::store::{Writer, lock_live_catalog, resolve_catalog};
use crate::names::{MAX_NAME_CHARS, RESERVED_PREFIX, RESERVED_SCHEMA_NAME};
use crate::volumes::create::create_personal_files;

/// How often the backfill looks for what is missing.
pub const PERIOD: Duration = Duration::from_secs(5 * 60);

/// How many people the backfill lists at a time.
const BATCH: i64 = 500;

/// Names no person's schema takes: the alias of the caller's own schema and the schemas every catalog has.
const TAKEN: [&str; 3] = ["me", "default", RESERVED_SCHEMA_NAME];

/// The name a person's schema takes when no other schema has it: the local part of their address, or their display
/// name without one, lower-cased, with every character outside `a-z 0-9 _` as `_`.
#[must_use]
pub fn schema_name(email: Option<&str>, display: &str) -> String {
    let text = email.map_or(display, |email| {
        email.rsplit_once('@').map_or(email, |(local, _)| local)
    });
    let name: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '_' => c,
            _ => '_',
        })
        .collect();
    let name = if name.chars().all(|c| c == '_')
        || name.starts_with(|c: char| c.is_ascii_digit())
        || name.starts_with(RESERVED_PREFIX)
    {
        format!("u_{name}")
    } else {
        name
    };
    // A schema name never has the form of an id.
    let name = if has_id_form(&name) {
        format!("u__{name}")
    } else {
        name
    };
    cut(&name, MAX_NAME_CHARS).to_owned()
}

/// The `n`th name to try for `base`: itself, then `base_2`, `base_3` and on, cut to fit a schema name.
fn candidate(base: &str, n: u32) -> String {
    if n <= 1 {
        return base.to_owned();
    }
    let suffix = format!("_{n}");
    format!(
        "{}{suffix}",
        cut(base, MAX_NAME_CHARS.saturating_sub(suffix.len()))
    )
}

/// The first `len` bytes of `name`, which is ASCII.
fn cut(name: &str, len: usize) -> &str {
    name.get(..len).unwrap_or(name)
}

/// Makes the schema of `person` with its `files` volume in the workspace `conn` is a transaction of, if they have
/// none, and answers whether it did. A principal that is no active or pending person gets nothing, and so does every
/// one while the workspace has no managed `users` catalog. A schema in the trash is theirs still.
///
/// # Errors
/// The database failed.
pub async fn ensure(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    let Some(catalog) = resolve_catalog(conn, &CatalogRef::Me).await? else {
        return Ok(false);
    };
    if catalog.kind != "managed" {
        return Ok(false);
    }
    // Locked, so that no schema is made for a person whose deactivation commits meanwhile; one that starts now
    // waits, and so sees this schema among what they own.
    let Some(found) = sqlx::query(
        "SELECT name, email FROM principals \
         WHERE org_id = $1 AND id = $2 AND kind = 'person' AND state <> 'deactivated' FOR SHARE",
    )
    .bind(org)
    .bind(person)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(false);
    };
    match lock_live_catalog(conn, &catalog).await {
        Ok(()) => {}
        Err(IcebergError::Store(e)) => return Err(e),
        // Dropped meanwhile.
        Err(_) => return Ok(false),
    }
    let writer = Writer {
        org_id: org,
        workspace_id: workspace,
        principal: person,
    };
    let base = schema_name(
        found.try_get::<Option<&str>, _>("email")?,
        found.try_get("name")?,
    );
    // The keys that could clash with a candidate: `base` or a cut of it with a suffix.
    let stem = cut(&base, MAX_NAME_CHARS - 16);
    let mut taken: BTreeSet<String> = TAKEN.map(str::to_owned).into();
    let mut n = 1;
    loop {
        // Live or in the trash, it is theirs; `files` is made with the schema alone, so one they dropped or renamed
        // stays so.
        if has_schema(conn, org, workspace, catalog.id, person).await? {
            return Ok(false);
        }
        let used: Vec<String> = sqlx::query_scalar(
            "SELECT name_key FROM schemas \
             WHERE org_id = $1 AND workspace_id = $2 AND catalog_id = $3 AND starts_with(name_key, $4)",
        )
        .bind(org)
        .bind(workspace)
        .bind(catalog.id)
        .bind(stem)
        .fetch_all(&mut *conn)
        .await?;
        taken.extend(used);
        let mut name = candidate(&base, n);
        while taken.contains(&name) {
            n += 1;
            name = candidate(&base, n);
        }
        // No conflict target: a clash on the name or on the person's one schema inserts nothing and leaves the
        // transaction usable.
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, personal_of, \
             created_by) VALUES ($1, $2, gen_random_uuid(), $3, $4, $4, $5, $5, $5) \
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(org)
        .bind(workspace)
        .bind(catalog.id)
        .bind(&name)
        .bind(person)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(schema) = inserted {
            create_personal_files(conn, writer, schema).await?;
            return Ok(true);
        }
        taken.insert(name);
    }
}

/// Whether the person has a schema in the catalog, live or in the trash.
async fn has_schema(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    catalog: Uuid,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM schemas \
         WHERE org_id = $1 AND workspace_id = $2 AND catalog_id = $3 AND personal_of = $4)",
    )
    .bind(org)
    .bind(workspace)
    .bind(catalog)
    .bind(person)
    .fetch_one(conn)
    .await
}

/// Whether the person is a member of the workspace, themselves or through a team, with the rows that say so held
/// until the transaction ends.
async fn still_member(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    person: Uuid,
) -> Result<bool, sqlx::Error> {
    let direct = sqlx::query(
        "SELECT 1 FROM workspace_members \
         WHERE org_id = $1 AND workspace_id = $2 AND principal_id = $3 FOR SHARE",
    )
    .bind(org)
    .bind(workspace)
    .bind(person)
    .fetch_optional(&mut *conn)
    .await?;
    if direct.is_some() {
        return Ok(true);
    }
    let through_team = sqlx::query(
        "SELECT 1 FROM workspace_members m \
         JOIN team_members t ON t.org_id = m.org_id AND t.team_id = m.principal_id \
         WHERE m.org_id = $1 AND m.workspace_id = $2 AND t.principal_id = $3 FOR SHARE",
    )
    .bind(org)
    .bind(workspace)
    .bind(person)
    .fetch_all(conn)
    .await?;
    Ok(!through_team.is_empty())
}

/// The step that gives a new member their schema.
#[derive(Debug, Clone, Copy, Default)]
pub struct PersonalSchemas;

impl MemberStep for PersonalSchemas {
    fn joined<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        org: Uuid,
        workspace: Uuid,
        principal: Uuid,
    ) -> Joined<'a> {
        Box::pin(async move {
            ensure(tx, org, workspace, principal)
                .await
                .map(|_| ())
                .map_err(|e| {
                    let code = e.as_database_error().and_then(|d| d.code());
                    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
                        .with_cause(
                            Cause::new("a member's personal schema").sqlstate(code.as_deref()),
                        )
                })
        })
    }
}

/// The people the backfill has something to make for, in every organization, after the last one it listed.
const MISSING: &str = "\
    WITH members AS ( \
        SELECT org_id, workspace_id, principal_id FROM workspace_members \
        UNION \
        SELECT m.org_id, m.workspace_id, t.principal_id FROM workspace_members m \
        JOIN team_members t ON t.org_id = m.org_id AND t.team_id = m.principal_id) \
    SELECT m.org_id, m.workspace_id, m.principal_id FROM members m \
    JOIN workspaces w ON w.org_id = m.org_id AND w.id = m.workspace_id AND w.state = 'active' \
    JOIN principals p ON p.org_id = m.org_id AND p.id = m.principal_id AND p.kind = 'person' \
        AND p.state <> 'deactivated' \
    JOIN catalogs c ON c.org_id = m.org_id AND c.workspace_id = m.workspace_id AND c.role = 'users' \
        AND c.kind = 'managed' AND c.deleted_at IS NULL \
    WHERE (m.org_id, m.workspace_id, m.principal_id) > ($1, $2, $3) \
        AND NOT EXISTS (SELECT 1 FROM schemas s WHERE s.org_id = c.org_id AND s.workspace_id = c.workspace_id \
            AND s.catalog_id = c.id AND s.personal_of = m.principal_id) \
    ORDER BY m.org_id, m.workspace_id, m.principal_id LIMIT $4";

/// Makes the personal schemas that are missing. Any number of processes may run it at once.
#[derive(Debug, Clone)]
pub struct Backfill {
    store: Store,
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Filled {
    /// The people something was made for.
    pub made: usize,
    /// The people nothing could be made for, each with why; the next pass tries again.
    pub failed: Vec<(Uuid, StoreError)>,
}

impl Backfill {
    /// Over `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    /// Makes everything missing now.
    ///
    /// # Errors
    /// The list of who lacks a schema could not be read.
    pub async fn pass(&self) -> Result<Filled, StoreError> {
        let mut filled = Filled::default();
        let mut after = (Uuid::nil(), Uuid::nil(), Uuid::nil());
        loop {
            let mut tx = self.store.cross_organization().await?;
            let missing: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(MISSING)
                .bind(after.0)
                .bind(after.1)
                .bind(after.2)
                .bind(BATCH)
                .fetch_all(&mut *tx)
                .await?;
            tx.rollback().await?;
            let Some(last) = missing.last() else {
                return Ok(filled);
            };
            after = *last;
            for (org, workspace, person) in missing {
                match self.fill(org, workspace, person).await {
                    Ok(made) => filled.made += usize::from(made),
                    Err(e) => filled.failed.push((person, e)),
                }
            }
        }
    }

    async fn fill(&self, org: Uuid, workspace: Uuid, person: Uuid) -> Result<bool, StoreError> {
        let mut tx = self.store.workspace(org, workspace).await?;
        let made = ensure(&mut tx, org, workspace, person).await?;
        // The list was read before: they may have left since. After `ensure`, which locks the principal first, as a
        // removal does.
        if made && !still_member(&mut tx, org, workspace, person).await? {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(made)
    }

    /// Passes every [`PERIOD`] until dropped, the first one at once; each pass or person that fails is reported.
    pub async fn run(&self, mut report: impl FnMut(&StoreError) + Send) {
        loop {
            match self.pass().await {
                Ok(filled) => filled.failed.iter().for_each(|(_, e)| report(e)),
                Err(e) => report(&e),
            }
            tokio::time::sleep(PERIOD).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{candidate, schema_name};

    #[test]
    fn the_name_comes_from_the_local_part_in_the_letters_a_schema_takes() {
        assert_eq!(
            schema_name(Some("Asha.Rao+x@Example.com"), "A"),
            "asha_rao_x"
        );
        assert_eq!(schema_name(None, "Asha Rao"), "asha_rao");
        assert_eq!(schema_name(Some("me@example.com"), "A"), "me");
        assert_eq!(schema_name(Some("jos\u{e9}@example.com"), "A"), "jos_");
    }

    #[test]
    fn a_name_no_schema_could_have_gets_u_in_front() {
        assert_eq!(schema_name(Some("7of9@x.io"), "A"), "u_7of9");
        assert_eq!(schema_name(Some("...@x.io"), "A"), "u____");
        assert_eq!(schema_name(None, ""), "u_");
        assert_eq!(schema_name(Some("__root@x.io"), "A"), "u___root");
        let id = "ws_0123456789abcdefghjkmnpqrs";
        assert_eq!(schema_name(None, id), format!("u__{id}"));
    }

    #[test]
    fn a_long_name_is_cut_to_fit_with_its_suffix() {
        let base = schema_name(None, &"a".repeat(400));
        assert_eq!(base.len(), 255);
        assert_eq!(candidate(&base, 1), base);
        assert_eq!(candidate(&base, 12), format!("{}_12", "a".repeat(252)));
        assert_eq!(candidate("asha", 2), "asha_2");
    }
}
