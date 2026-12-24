// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What the router reports to `platformd` (`router.md` §6.2 and §7, readings RO15 and RO16), on the program-internal
//! listener, for `krishiv-router` only. The router has no path into Postgres and sends again whatever it got no
//! `2xx` for, so both routes may be called twice with one message.
//!
//! - `POST /internal/v1/router-refusals`: the network allowlist's refusals. A **single** is one denial
//!   ([`count_denial`]): its `network.connection.refused` record is written unless a cap of the shared counters is
//!   reached. A **count** adds to a counter, with no record, once per (router copy, its start, minute, key)
//!   ([`add_refusal_counts`]).
//! - `POST /internal/v1/router-usage`: the bytes a copy passed per compute, path and hour, one `router_bytes` row a
//!   record, once per record `id`.
//!
//! **A message is taken in parts**, one transaction per workspace and at most [`BATCH`] singles, counts or records, so a
//! call that fails half way keeps what it committed and the next send goes on from there. Counts and usage records
//! are exact over that; singles are not sent again: the router counts a batch it got no answer for, so those
//! refusals may be counted twice (`router.md` §6.2).
//!
//! **A record of a workspace that does not exist is left out, logged and answered `200`**: refused, it would hold
//! back every later minute or hour of the copy, which sends oldest first. A message that breaks the wire format
//! is `400` and nothing of it is taken.
//!
//! A single is counted in `platformd`'s current minute. A count is counted in the
//! minute the router names, or in the current one when that is still to come: a row of a far minute would not be
//! swept into its summary until then.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{FromRef, State};
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::internal::{CallerKind, InternalCaller, Object, Program};
use krishiv_platform_api::{
    ApiJson, ApiRouter, Audit, HttpError, Listener, Method, MountError, RouteEntry,
};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{self, AuditRecord, Outcome, RecordTable};
use krishiv_platform_store::records::denials::{
    CountSender, Denial, REFUSAL_ACTION, RefusalCount, RefusalKey, Verdict, add_refusal_counts,
    count_denial,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::wake_route::{MAX_NAME, MAX_ROUTER_ID};

/// The largest body of either route: a minute of a scan is 101 counts for each (workspace, name), and a message
/// refused for its size would be sent again until the router drops it.
pub const BODY_LIMIT: usize = 16 << 20;

/// Singles, counts or usage records written by one transaction.
pub const BATCH: usize = 1000;

/// The longest `reason` taken.
const MAX_REASON: usize = 64;

/// How long a count's receipt is kept. The router keeps an undelivered count for 15 minutes.
pub const RECEIPTS_KEPT: SignedDuration = SignedDuration::from_hours(1);

/// How often the housekeeping work removes receipts past [`RECEIPTS_KEPT`].
pub const HOUSEKEEPING_PERIOD: SignedDuration = SignedDuration::from_secs(10 * 60);

/// Receipts one housekeeping step removes at most.
const REMOVED: i64 = 1000;

const ROUTER: &[CallerKind] = &[CallerKind::Program {
    program: Program::Router,
    role: None,
}];

/// `POST /internal/v1/router-refusals`.
pub static REFUSALS: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/router-refusals",
    Listener::ProgramInternal,
    ROUTER,
    Object::CheckedByHandler("each record's workspace exists, else the record is left out"),
    Audit::Action(REFUSAL_ACTION),
)
.body_limit(BODY_LIMIT);

/// `POST /internal/v1/router-usage`. A meter reading, not a decision or a change somebody made: no audit record.
pub static USAGE: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/v1/router-usage",
    Listener::ProgramInternal,
    ROUTER,
    Object::CheckedByHandler("each record's workspace exists, else the record is left out"),
    Audit::ReadNotRecorded,
)
.body_limit(BODY_LIMIT);

/// The routes' entries, for the route table `platformd` assembles.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&REFUSALS, &USAGE]
}

/// What the routes share.
#[derive(Debug, Clone)]
pub struct RouterRecords {
    /// The store.
    pub store: Store,
    /// The minute a refusal is counted in.
    pub clock: Arc<dyn Clock>,
}

/// Mounts both routes on an internal router (the program-internal listener) whose state gives a [`RouterRecords`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    RouterRecords: FromRef<S>,
{
    router.mount(&REFUSALS, refusals)?.mount(&USAGE, usage)
}

/// The body of `router-refusals` (RO15).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusals {
    /// The router copy.
    pub router_id: String,
    /// The copy's start, in milliseconds since the epoch.
    pub incarnation: u64,
    /// Refusals sent one by one.
    pub singles: Vec<Single>,
    /// Refusals not sent one by one, per minute and key.
    pub counts: Vec<Count>,
}

/// One refused connection.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Single {
    /// The workspace of the name's row.
    pub workspace_id: Uuid,
    /// The client's address.
    pub source_addr: IpAddr,
    /// The name asked for.
    pub name: String,
    /// Why (`not_listed`, `private_link_only`, `unknown_mode`, `stale`).
    pub reason: String,
    /// When, in milliseconds since the epoch, by the router's clock.
    pub at_ms: u64,
}

/// The refusals of one key and minute.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Count {
    /// The workspace of the name's row.
    pub workspace_id: Uuid,
    /// The minute's start, in seconds since the epoch.
    pub minute_start: u64,
    /// The client's address; `None` for the (workspace, name) key.
    pub source_addr: Option<IpAddr>,
    /// The name asked for.
    pub name: String,
    /// How many.
    pub count: u64,
}

/// The body of `router-usage` (RO16).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    /// The router copy.
    pub router_id: String,
    /// The copy's start, in milliseconds since the epoch.
    pub incarnation: u64,
    /// The records of one hour.
    pub records: Vec<UsageRecord>,
}

/// How a client reached the router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    /// The public listener.
    Public,
    /// The private endpoint's listener.
    PrivateLink,
}

impl Path {
    const fn text(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::PrivateLink => "private_link",
        }
    }
}

/// The bytes of one compute and path in one hour.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageRecord {
    /// The router's hash of the copy, its start, the hour and the key: 32 lower-case hex digits.
    pub id: String,
    /// The hour's start, in seconds since the epoch.
    pub period_start: u64,
    /// The copy that counted.
    pub copy_id: String,
    /// That copy's start.
    pub incarnation: u64,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The compute. Not looked up: it may be gone since, and its bytes are still the workspace's.
    pub compute_id: Uuid,
    /// How the clients came.
    pub path: Path,
    /// Client to member.
    pub bytes_in: u64,
    /// Member to client.
    pub bytes_out: u64,
    /// Connections opened in the hour.
    pub connections: u64,
}

/// The answer of both routes. The router reads the status only; the numbers are for a person and the tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Taken {
    /// Records new to `platformd`.
    pub taken: u64,
    /// Counts or usage records it had already.
    pub repeated: u64,
    /// Records of a workspace that does not exist, left out.
    pub unknown_workspace: u64,
}

fn invalid(message: &'static str) -> HttpError {
    HttpError(ApiError::new(ErrorCode::InvalidRequest, message))
}

fn internal(error: impl Into<StoreError>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
            .with_cause(krishiv_platform_api::store_cause(&error.into())),
    )
}

/// The caller check in front of the handlers admitted only the router; without it nothing runs.
fn caught(caller: Option<&Extension<InternalCaller>>) -> Result<(), HttpError> {
    caller.map(drop).ok_or_else(|| {
        HttpError(ApiError::new(
            ErrorCode::Unauthenticated,
            "Only the router sends its records.",
        ))
    })
}

/// A number as Postgres's `bigint` holds it.
fn bigint(n: u64) -> Result<i64, HttpError> {
    i64::try_from(n).map_err(|_| invalid("A number is out of range."))
}

/// A text of 1 to `max` bytes with no control character (Postgres's `text` holds no NUL).
fn plain(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

/// `seconds` since the epoch, when it starts a period of `period` seconds.
fn start(seconds: u64, period: i64) -> Result<Timestamp, HttpError> {
    let seconds = bigint(seconds)?;
    if seconds % period != 0 {
        return Err(invalid("A period does not start on its boundary."));
    }
    Timestamp::from_second(seconds).map_err(|_| invalid("A time is out of range."))
}

/// The organization of each of `workspaces` that exists (a deleted one's row still does).
async fn organizations(
    store: &Store,
    workspaces: &[Uuid],
) -> Result<HashMap<Uuid, Uuid>, HttpError> {
    let mut tx = store.cross_organization().await.map_err(internal)?;
    let rows = sqlx::query!(
        "SELECT id, org_id FROM workspaces WHERE id = ANY ($1)",
        workspaces,
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(rows.into_iter().map(|r| (r.id, r.org_id)).collect())
}

/// Adds `n` records of a workspace that does not exist to `taken`, and says so in the log.
fn left_out(taken: &mut Taken, route: &RouteEntry, workspace: Uuid, n: usize) {
    tracing::warn!(route = route.path, workspace_id = %workspace, "the router's records name no workspace");
    taken.unknown_workspace += n as u64;
}

/// What one message says of one workspace.
#[derive(Debug, Default)]
struct Refused<'a> {
    /// Each single with its time as text.
    singles: Vec<(&'a Single, String)>,
    counts: Vec<RefusalCount<'a>>,
}

/// `POST /internal/v1/router-refusals`.
async fn refusals(
    State(api): State<RouterRecords>,
    caller: Option<Extension<InternalCaller>>,
    ApiJson(message): ApiJson<Refusals>,
) -> Result<ApiJson<Taken>, HttpError> {
    caught(caller.as_ref())?;
    let incarnation = bigint(message.incarnation)?;
    let names_fit = message.singles.iter().all(|s| plain(&s.name, MAX_NAME))
        && message.counts.iter().all(|c| plain(&c.name, MAX_NAME));
    if !plain(&message.router_id, MAX_ROUTER_ID)
        || !names_fit
        || !message.singles.iter().all(|s| plain(&s.reason, MAX_REASON))
    {
        return Err(invalid(
            "router_id, a name or a reason is empty or too long.",
        ));
    }
    let now = api.clock.now();
    let minute = Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60))
        .map_err(|_| invalid("A time is out of range."))?;

    let mut workspaces: BTreeMap<Uuid, Refused<'_>> = BTreeMap::new();
    for single in &message.singles {
        let at = Timestamp::from_millisecond(bigint(single.at_ms)?)
            .map_err(|_| invalid("A time is out of range."))?;
        let of = workspaces.entry(single.workspace_id).or_default();
        of.singles.push((single, at.to_string()));
    }
    for count in &message.counts {
        let sent_minute = start(count.minute_start, 60)?;
        if count.count == 0 {
            return Err(invalid("A count is at least 1."));
        }
        let of = workspaces.entry(count.workspace_id).or_default();
        of.counts.push(RefusalCount {
            key: count.source_addr.map_or(
                RefusalKey::Name { name: &count.name },
                |source_address| RefusalKey::Address {
                    source_address: source_address.to_canonical(),
                    name: &count.name,
                },
            ),
            sent_minute,
            minute: sent_minute.min(minute),
            count: bigint(count.count)?,
        });
    }

    let ids: Vec<Uuid> = workspaces.keys().copied().collect();
    let organizations = organizations(&api.store, &ids).await?;
    let mut taken = Taken::default();
    for (workspace, refused) in workspaces {
        let Refused {
            mut singles,
            mut counts,
        } = refused;
        let Some(&org) = organizations.get(&workspace) else {
            let n = singles.len() + counts.len();
            left_out(&mut taken, &REFUSALS, workspace, n);
            continue;
        };
        // One lock order for every writer of the counters: minute, name, the name's own key before its addresses.
        singles.sort_by_key(|(s, _)| (s.name.as_str(), s.source_addr.to_canonical()));
        counts.sort_by_key(|c| {
            let (name, address) = match c.key {
                RefusalKey::Name { name } => (name, None),
                RefusalKey::Address {
                    source_address,
                    name,
                } => (name, Some(source_address)),
            };
            (c.minute, name, address)
        });
        for batch in singles.chunks(BATCH) {
            let mut tx = api
                .store
                .workspace(org, workspace)
                .await
                .map_err(internal)?;
            for (single, at) in batch {
                let id = Uuid::now_v7();
                let source_address = single.source_addr.to_canonical();
                let denial = Denial::Refusal {
                    source_address,
                    name: &single.name,
                };
                let verdict = count_denial(&mut tx, &denial, minute, id)
                    .await
                    .map_err(internal)?;
                if verdict == Verdict::CountOnly {
                    continue;
                }
                let outcome = Outcome::Denied {
                    chain: None,
                    reason_class: Some(&single.reason),
                };
                let details = [
                    ("refused_at", at.as_str()),
                    ("router_id", message.router_id.as_str()),
                ];
                let mut record =
                    AuditRecord::new(id, RecordTable::Workspace, REFUSAL_ACTION, outcome);
                record.client_ip = Some(source_address);
                record.object = Some(audit::Object {
                    kind: "compute",
                    id: None,
                    name: Some(&single.name),
                });
                record.details = &details;
                audit::write_record(&mut tx, &record)
                    .await
                    .map_err(internal)?;
            }
            tx.commit().await.map_err(internal)?;
            taken.taken += batch.len() as u64;
        }
        let sender = CountSender {
            router_id: &message.router_id,
            incarnation,
        };
        for batch in counts.chunks(BATCH) {
            let mut tx = api
                .store
                .workspace(org, workspace)
                .await
                .map_err(internal)?;
            let new = add_refusal_counts(&mut tx, sender, batch)
                .await
                .map_err(internal)?;
            tx.commit().await.map_err(internal)?;
            add(&mut taken, new, batch.len());
        }
    }
    Ok(ApiJson(taken))
}

/// Adds a batch of `sent` records of which `new` were new.
fn add(taken: &mut Taken, new: i64, sent: usize) {
    let new = u64::try_from(new).unwrap_or(0);
    taken.taken += new;
    taken.repeated += (sent as u64).saturating_sub(new);
}

/// `POST /internal/v1/router-usage`.
async fn usage(
    State(api): State<RouterRecords>,
    caller: Option<Extension<InternalCaller>>,
    ApiJson(message): ApiJson<Usage>,
) -> Result<ApiJson<Taken>, HttpError> {
    caught(caller.as_ref())?;
    if !plain(&message.router_id, MAX_ROUTER_ID) {
        return Err(invalid("router_id is empty or too long."));
    }
    let mut workspaces: BTreeMap<Uuid, Vec<&UsageRecord>> = BTreeMap::new();
    for record in &message.records {
        // Everything the table checks, so a record it would refuse is a `400` before anything is written.
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if record.id.len() != 32 || !record.id.bytes().all(hex) {
            return Err(invalid("A record's id is not 32 hex digits."));
        }
        if !plain(&record.copy_id, MAX_ROUTER_ID) {
            return Err(invalid("copy_id is empty or too long."));
        }
        start(record.period_start, 3600)?;
        for n in [
            record.incarnation,
            record.bytes_in,
            record.bytes_out,
            record.connections,
        ] {
            bigint(n)?;
        }
        workspaces
            .entry(record.workspace_id)
            .or_default()
            .push(record);
    }
    let ids: Vec<Uuid> = workspaces.keys().copied().collect();
    let organizations = organizations(&api.store, &ids).await?;
    let mut taken = Taken::default();
    for (workspace, mut records) in workspaces {
        let Some(&org) = organizations.get(&workspace) else {
            left_out(&mut taken, &USAGE, workspace, records.len());
            continue;
        };
        // Two sends of one message at once wait for each other's rows in one order.
        records.sort_by(|a, b| a.id.cmp(&b.id));
        for batch in records.chunks(BATCH) {
            let new = insert_usage(&api.store, org, workspace, batch).await?;
            add(&mut taken, new, batch.len());
        }
    }
    Ok(ApiJson(taken))
}

/// Writes `records` of one workspace in one transaction; answers how many were new.
async fn insert_usage(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    records: &[&UsageRecord],
) -> Result<i64, HttpError> {
    fn numbers(
        records: &[&UsageRecord],
        of: impl Fn(&UsageRecord) -> u64,
    ) -> Result<Vec<i64>, HttpError> {
        records.iter().map(|r| bigint(of(r))).collect()
    }
    let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
    let copies: Vec<String> = records.iter().map(|r| r.copy_id.clone()).collect();
    let computes: Vec<Uuid> = records.iter().map(|r| r.compute_id).collect();
    let paths: Vec<String> = records.iter().map(|r| r.path.text().to_owned()).collect();
    let mut tx = store.workspace(org, workspace).await.map_err(internal)?;
    let new = sqlx::query_scalar!(
        r#"WITH fresh AS (
               INSERT INTO router_bytes (org_id, workspace_id, id, period_start, copy_id, incarnation, compute_id,
                                         path, bytes_in, bytes_out, connections)
               SELECT $1, $2, r.id, to_timestamp(r.period_start), r.copy_id, r.incarnation, r.compute_id, r.path,
                      r.bytes_in, r.bytes_out, r.connections
               FROM unnest($3::text[], $4::bigint[], $5::text[], $6::bigint[], $7::uuid[], $8::text[],
                           $9::bigint[], $10::bigint[], $11::bigint[]) WITH ORDINALITY
                    AS r (id, period_start, copy_id, incarnation, compute_id, path, bytes_in, bytes_out,
                          connections, ord)
               ORDER BY r.ord
               ON CONFLICT (org_id, workspace_id, id) DO NOTHING
               RETURNING 1
           )
           SELECT count(*) AS "new!" FROM fresh"#,
        org,
        workspace,
        &ids,
        &numbers(records, |r| r.period_start)?,
        &copies,
        &numbers(records, |r| r.incarnation)?,
        &computes,
        &paths,
        &numbers(records, |r| r.bytes_in)?,
        &numbers(records, |r| r.bytes_out)?,
        &numbers(records, |r| r.connections)?,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(new)
}

/// Removes the receipts of counts past [`RECEIPTS_KEPT`], one workspace a step.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReceiptsRemoval;

/// The receipts' work, registered by every process that runs the housekeeping loop.
#[must_use]
pub fn receipts_work() -> Vec<Arc<dyn Work>> {
    vec![Arc::new(ReceiptsRemoval)]
}

impl ReceiptsRemoval {
    async fn step(tx: &mut CrossOrgTx, now: Timestamp) -> Result<Step, StoreError> {
        let before = now.checked_sub(RECEIPTS_KEPT).map_err(|e| {
            StoreError::Refused(format!("router_count_receipts: {now} - kept: {e}"))
        })?;
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', '', true) AS org, set_config('krishiv.workspace_id', '', true) AS ws"
        )
        .fetch_one(&mut **tx)
        .await?;
        let Some(holder) = sqlx::query!(
            "SELECT org_id, workspace_id FROM router_count_receipts \
             WHERE received_at <= to_timestamp($1::bigint / 1000000.0) ORDER BY received_at LIMIT 1",
            before.as_microsecond(),
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(Step::Done);
        };
        sqlx::query!(
            "SELECT set_config('krishiv.org_id', $1, true) AS org, set_config('krishiv.workspace_id', $2, true) AS ws",
            holder.org_id.to_string(),
            holder.workspace_id.to_string(),
        )
        .fetch_one(&mut **tx)
        .await?;
        let removed = sqlx::query!(
            "DELETE FROM router_count_receipts \
             WHERE (org_id, workspace_id, router_id, incarnation, minute, key_hash) IN ( \
                 SELECT org_id, workspace_id, router_id, incarnation, minute, key_hash FROM router_count_receipts \
                 WHERE org_id = $1 AND workspace_id = $2 AND received_at <= to_timestamp($3::bigint / 1000000.0) \
                 LIMIT $4)",
            holder.org_id,
            holder.workspace_id,
            before.as_microsecond(),
            REMOVED,
        )
        .execute(&mut **tx)
        .await?
        .rows_affected();
        Ok(if removed > 0 { Step::More } else { Step::Done })
    }
}

impl Work for ReceiptsRemoval {
    fn name(&self) -> &'static str {
        "computes.router_receipts"
    }

    fn period(&self) -> SignedDuration {
        HOUSEKEEPING_PERIOD
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(Self::step(tx, now))
    }
}
