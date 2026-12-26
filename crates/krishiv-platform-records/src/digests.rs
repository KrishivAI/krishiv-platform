// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The daily audit digests of the cloud edition: one per holder and UTC day, the holder an organization or one of
//! its workspaces.
//!
//! **A workspace's digest** is the SHA-256 of the day's `audit_records` rows in id order. Each row is the text of a
//! JSON array of [`COLUMNS`] (with `workspace_id` after `org_id`), at time zone UTC, and a newline.
//!
//! **The organization's digest** is the SHA-256 of the day's `org_audit_records` rows, read the same way, then the
//! 32 bytes of each of the day's workspace digests in workspace id order, then the 32 bytes of the organization's
//! digest before it, so a changed day changes every later one.
//!
//! A day is digested [`GRACE`] after its end. A record that arrives for it later is not in its digest. The first
//! run of an organization digests the last due day; after that no day is left out. An organization whose digest
//! fails is passed over for the rest of the run, so it holds no other back; the run then fails, naming it.

use std::sync::{Mutex, PoisonError};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError, TenantTx};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// How long after a day's end its digest is taken.
pub const GRACE: SignedDuration = SignedDuration::from_hours(1);

/// The columns of a record's line: every column but the database's own ordering (`insert_order`, `position`,
/// `positioned_at`). A workspace's records have `workspace_id` as well, second.
pub const COLUMNS: [&str; 31] = [
    "org_id",
    "at",
    "id",
    "source",
    "principal_id",
    "principal_name",
    "principal_kind",
    "actor_id",
    "actor_name",
    "actor_kind",
    "token_id",
    "on_behalf_of",
    "client_ip",
    "user_agent",
    "client",
    "action",
    "object_kind",
    "object_id",
    "object_name",
    "privilege",
    "outcome",
    "reason_class",
    "chain",
    "changes",
    "details",
    "support_id",
    "trace_id",
    "compute_id",
    "session_id",
    "query_id",
    "repeat_count",
];

/// Rows of one fetch.
const FETCH: &str = "FETCH 1000 FROM audit_digest";

/// `records.audit_digests`: every hour, the cloud edition's organizations, one day of one organization a step.
#[derive(Debug)]
pub struct AuditDigests {
    store: Store,
    /// The last organization that is up to date in this run.
    after: Mutex<Uuid>,
    /// The organizations of this run whose digest failed, each with why.
    failed: Mutex<Vec<String>>,
}

impl AuditDigests {
    /// The job on `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store,
            after: Mutex::default(),
            failed: Mutex::default(),
        }
    }

    fn after(&self) -> std::sync::MutexGuard<'_, Uuid> {
        self.after.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn failed(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn step(&self, tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let due = now.saturating_sub(GRACE).map_err(out_of_range)?;
        let due = due
            .to_zoned(TimeZone::UTC)
            .date()
            .yesterday()
            .map_err(out_of_range)?;
        let after = *self.after();
        let org: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM organizations WHERE id > $1 AND plan <> 'open' ORDER BY id LIMIT 1",
        )
        .bind(after)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(org) = org else {
            let failed = self.failed().join("; ");
            if failed.is_empty() {
                return Ok(Step::Done);
            }
            return Err(StoreError::Schema(format!(
                "audit digests failed for: {failed}"
            )));
        };
        match self.organization(tx, org, due).await {
            Ok(true) => {}
            Ok(false) => *self.after() = org,
            Err(e) => {
                self.failed().push(format!("organization {org}: {e}"));
                *self.after() = org;
            }
        }
        Ok(Step::More)
    }

    /// Digests the next day of `org` that is due by `due`; `false` when it has none.
    async fn organization(
        &self,
        tx: &mut CrossOrgTx,
        org: Uuid,
        due: Date,
    ) -> Result<bool, StoreError> {
        let mut org_tx = self.store.organization(org).await?;
        let last: Option<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT day::text, sha256 FROM audit_digests WHERE org_id = $1 AND holder = 'org' \
             ORDER BY day DESC LIMIT 1",
        )
        .bind(org)
        .fetch_optional(&mut *org_tx)
        .await?;
        let day = match &last {
            Some((last, _)) => last
                .parse::<Date>()
                .and_then(Date::tomorrow)
                .map_err(out_of_range)?,
            None => due,
        };
        if day > due {
            org_tx.rollback().await?;
            return Ok(false);
        }
        self.digest(tx, org_tx, org, day, last.map(|(_, sha)| sha))
            .await?;
        Ok(true)
    }

    /// Writes the digests of `day` for the organization and each workspace it had by the day's end.
    async fn digest(
        &self,
        tx: &mut CrossOrgTx,
        mut org_tx: TenantTx,
        org: Uuid,
        day: Date,
        previous: Option<Vec<u8>>,
    ) -> Result<(), StoreError> {
        let next = day.tomorrow().map_err(out_of_range)?;
        let workspaces: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM workspaces WHERE org_id = $1 \
             AND created_at < $2::date::timestamp AT TIME ZONE 'UTC' ORDER BY id",
        )
        .bind(org)
        .bind(next.to_string())
        .fetch_all(&mut **tx)
        .await?;
        let mut digests = Vec::with_capacity(workspaces.len());
        for workspace in workspaces {
            let mut ws_tx = self.store.workspace(org, workspace).await?;
            let mut hash = Sha256::new();
            let rows = hash_rows(&mut ws_tx, &mut hash, org, Some(workspace), day, next).await?;
            ws_tx.rollback().await?;
            digests.push((workspace, rows, hash.finalize()));
        }
        let mut hash = Sha256::new();
        let rows = hash_rows(&mut org_tx, &mut hash, org, None, day, next).await?;
        for (_, _, digest) in &digests {
            hash.update(digest);
        }
        if let Some(previous) = &previous {
            hash.update(previous);
        }
        for (workspace, rows, digest) in &digests {
            insert(
                &mut org_tx,
                org,
                &workspace.to_string(),
                day,
                *rows,
                digest,
                None,
            )
            .await?;
        }
        let digest = hash.finalize();
        insert(&mut org_tx, org, "org", day, rows, &digest, previous).await?;
        org_tx.commit().await
    }
}

/// The query of a day's lines. The values are written into it, since a cursor's query takes them so: they are ids
/// and dates, whose texts hold no quote.
fn lines(org: Uuid, workspace: Option<Uuid>, day: Date, next: Date) -> String {
    let (table, columns, holder) = match workspace {
        Some(workspace) => (
            "audit_records",
            [&COLUMNS[..1], &["workspace_id"], &COLUMNS[1..]].concat(),
            format!(" AND workspace_id = '{workspace}'"),
        ),
        None => ("org_audit_records", COLUMNS.to_vec(), String::new()),
    };
    format!(
        "DECLARE audit_digest NO SCROLL CURSOR FOR \
         SELECT jsonb_build_array({})::text FROM {table} WHERE org_id = '{org}'{holder} \
           AND at >= timestamp '{day} 00:00' AT TIME ZONE 'UTC' \
           AND at < timestamp '{next} 00:00' AT TIME ZONE 'UTC' \
         ORDER BY id",
        columns.join(", ")
    )
}

/// Adds the day's lines to `hash` and returns how many there are.
async fn hash_rows(
    tx: &mut TenantTx,
    hash: &mut Sha256,
    org: Uuid,
    workspace: Option<Uuid>,
    day: Date,
    next: Date,
) -> Result<i64, StoreError> {
    sqlx::query("SET LOCAL TimeZone = 'UTC'")
        .execute(&mut **tx)
        .await?;
    sqlx::query(sqlx::AssertSqlSafe(lines(org, workspace, day, next)))
        .persistent(false)
        .execute(&mut **tx)
        .await?;
    let mut count = 0;
    loop {
        let fetched: Vec<String> = sqlx::query_scalar(FETCH).fetch_all(&mut **tx).await?;
        if fetched.is_empty() {
            break;
        }
        for line in &fetched {
            hash.update(line.as_bytes());
            hash.update(b"\n");
            count += 1;
        }
    }
    sqlx::query("CLOSE audit_digest").execute(&mut **tx).await?;
    Ok(count)
}

async fn insert(
    tx: &mut TenantTx,
    org: Uuid,
    holder: &str,
    day: Date,
    rows: i64,
    digest: &[u8],
    previous: Option<Vec<u8>>,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO audit_digests (org_id, holder, day, row_count, sha256, previous_sha256) \
         VALUES ($1, $2, $3::date, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(holder)
    .bind(day.to_string())
    .bind(rows)
    .bind(digest)
    .bind(previous)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn out_of_range(error: jiff::Error) -> StoreError {
    StoreError::Schema(format!(
        "a day of the audit digests is out of range: {error}"
    ))
}

impl Work for AuditDigests {
    fn name(&self) -> &'static str {
        "records.audit_digests"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn begin(&self) {
        *self.after() = Uuid::nil();
        self.failed().clear();
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx, now))
    }
}
