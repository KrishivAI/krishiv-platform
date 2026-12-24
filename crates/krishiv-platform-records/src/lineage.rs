// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Lineage (LI-1a): what was made from what.
//!
//! [`Lineage`] is the platform's [`LineageSink`]. A record becomes one row of `lineage_events` per (source, target)
//! pair, and each row that is new is folded into `lineage_edges` in the same statement, so an edge counts an event
//! once however often its record is sent.
//!
//! That rests on the event key, `<run>/<stream>/<UTC day>/<hash of the nodes>/<part>`: it is made here from the
//! record alone, never from the clock. The nodes are deduplicated and sorted by their stored form first, and the
//! pairs are cut into parts of [`PART_PAIRS`] in that order, so the same record gives the same parts from every
//! replica.
//!
//! [`coverage`] says since when each source of lineage is recorded, so that a reader does not take "nobody recorded
//! it" for "nothing reads it".

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::{Timestamp, tz::TimeZone};
use krishiv_platform_api::lineage::{
    LineageLeftOut, LineageNode, LineageObject, LineagePrincipalKind, LineageRecord,
    LineageRecorded, LineageRun, LineageSink, PipelineCopies, RecordedFuture,
};
use krishiv_platform_api::store_error;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{ApiError, ErrorCode};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

/// The most (source, target) pairs of one part, which is one statement and one event key.
pub const PART_PAIRS: usize = 1_000;

/// The most characters of a stored text or name. The node's identity is hashed from the whole text.
const TEXT_CHARS: usize = 4_096;

/// The longest caller's text that stands in an event key as it is; a longer one is hashed.
const KEY_TEXT_BYTES: usize = 128;

/// The [`LineageSink`] over `lineage_events` and `lineage_edges`.
#[derive(Debug, Clone)]
pub struct Lineage {
    copies: Arc<dyn PipelineCopies>,
}

impl Lineage {
    /// A sink that asks `copies` whether the pipeline of a record is a copy.
    #[must_use]
    pub fn new(copies: Arc<dyn PipelineCopies>) -> Self {
        Self { copies }
    }

    async fn store(
        &self,
        conn: &mut PgConnection,
        record: &LineageRecord,
    ) -> Result<LineageRecorded, ApiError> {
        let sources = stored_nodes(&record.sources);
        let targets = stored_nodes(&record.targets);
        let pairs = sources.len().saturating_mul(targets.len());
        if pairs == 0 {
            return Ok(LineageRecorded::default());
        }
        // Postgres keeps microseconds: cut here, so that the day is the day of the stored time.
        let at = Timestamp::from_microsecond(record.at.as_microsecond()).unwrap_or(record.at);
        let day = at.to_zoned(TimeZone::UTC).date();
        if let Some(left_out) = left_out(conn, day).await? {
            return Ok(LineageRecorded {
                events: 0,
                left_out: Some(left_out),
            });
        }
        let is_copy = match record.pipeline_id {
            Some(pipeline) => {
                self.copies
                    .is_copy(conn, record.workspace, pipeline)
                    .await?
            }
            None => false,
        };
        let head = EventHead {
            record,
            kind: kind(&record.run),
            key: key_prefix(record, day, &sources, &targets, pairs > PART_PAIRS),
            at: at.to_string(),
            day: format!("{day}T00:00:00Z"),
            is_copy,
        };
        let mut events = 0;
        for (part, first) in (0..pairs).step_by(PART_PAIRS).enumerate() {
            let end = pairs.min(first.saturating_add(PART_PAIRS));
            events += store_part(conn, &head, part, &sources, &targets, first..end).await?;
        }
        Ok(LineageRecorded {
            events,
            left_out: None,
        })
    }
}

impl LineageSink for Lineage {
    fn record<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        record: &'a LineageRecord,
    ) -> RecordedFuture<'a> {
        Box::pin(self.store(conn, record))
    }
}

/// What every event of a record has in common.
struct EventHead<'a> {
    record: &'a LineageRecord,
    kind: &'static str,
    /// The event key up to the part.
    key: String,
    at: String,
    day: String,
    is_copy: bool,
}

/// A node as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredNode {
    /// Its identity: `<kind>:<id>[:<sha256 of the text>][@<branch>]`.
    node: String,
    kind: &'static str,
    id: Option<Uuid>,
    branch: Option<Uuid>,
    text: Option<String>,
    name: Option<String>,
}

impl StoredNode {
    fn new(node: &LineageNode) -> Self {
        let (kind, id, text) = match &node.object {
            LineageObject::Table { object_id } => ("table", Some(*object_id), None),
            LineageObject::Volume {
                object_id,
                path_prefix,
            } => {
                let prefix = path_prefix.trim_matches('/');
                (
                    "volume",
                    Some(*object_id),
                    (!prefix.is_empty()).then(|| clean(prefix)),
                )
            }
            LineageObject::Outside {
                connection_id,
                remote_name,
            } => ("outside", Some(*connection_id), Some(clean(remote_name))),
            LineageObject::Path { redacted_url } => {
                ("path", None, Some(clean(&without_secrets(redacted_url))))
            }
        };
        let mut key = kind.to_owned();
        if let Some(id) = id {
            key.push(':');
            key.push_str(&id.to_string());
        }
        if let Some(text) = &text {
            key.push(':');
            key.push_str(&sha256(text));
        }
        if let Some(branch) = node.branch_id {
            key.push('@');
            key.push_str(&branch.to_string());
        }
        Self {
            node: key,
            kind,
            id,
            branch: node.branch_id,
            text: text.as_deref().map(shortened),
            name: node
                .name_at_time
                .as_deref()
                .map(|name| shortened(&clean(name))),
        }
    }
}

/// The distinct nodes, sorted by the bytes of their identity. Of several names for one node the smallest is kept, so
/// that the order they came in does not matter.
fn stored_nodes(nodes: &[LineageNode]) -> Vec<StoredNode> {
    let mut distinct: BTreeMap<String, StoredNode> = BTreeMap::new();
    for node in nodes.iter().map(StoredNode::new) {
        match distinct.get_mut(&node.node) {
            None => {
                distinct.insert(node.node.clone(), node);
            }
            Some(kept) => {
                kept.name = match (kept.name.take(), node.name) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
        }
    }
    distinct.into_values().collect()
}

/// Postgres text holds no NUL.
fn clean(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

fn shortened(text: &str) -> String {
    text.chars().take(TEXT_CHARS).collect()
}

fn sha256(text: &str) -> String {
    hex(Sha256::digest(text.as_bytes()).as_slice())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The address without what may be a secret: its query string, the fragment of a web address, and the user name and
/// password before the host. The caller is to have done this already; a signed URL that slips through must not reach
/// a table that is exported. A `?` in an object's key cuts that key short, which is the safe side. When it is not
/// clear where the host ends, as in `sftp://user:pa?ss@host`, only the scheme is kept.
fn without_secrets(url: &str) -> String {
    // A `://` after a `?` is part of the query string, not the end of a scheme.
    let Some((scheme, rest)) = url
        .split_once("://")
        .filter(|(scheme, _)| !scheme.contains('?'))
    else {
        return before(url, &['?']).to_owned();
    };
    let lower = scheme.to_ascii_lowercase();
    let ends: &[char] = if matches!(lower.as_str(), "http" | "https") {
        &['?', '#']
    } else {
        &['?']
    };
    let address = before(rest, ends);
    let cut = &rest[address.len()..];
    let (authority, path) = address.split_at(address.find('/').unwrap_or(address.len()));
    let authority = match authority.rsplit_once('@') {
        // Azure writes the container there: `abfss://container@account.dfs.core.windows.net/`.
        Some((container, _))
            if matches!(lower.as_str(), "abfs" | "abfss" | "wasb" | "wasbs")
                && !container.contains(':') =>
        {
            authority
        }
        Some((_, host)) => host,
        // The `?` or the `/` may stand in a password: what is before it is then not a host.
        None if (path.is_empty() && cut.contains('@'))
            || (authority.contains(':') && (path.contains('@') || cut.contains('@')))
            || !ports_are_numbers(authority) =>
        {
            return format!("{scheme}://");
        }
        None => authority,
    };
    format!("{scheme}://{authority}{path}")
}

fn before<'a>(text: &'a str, ends: &[char]) -> &'a str {
    text.find(ends).map_or(text, |end| &text[..end])
}

/// Whether what follows the `:` of each host is a port. It is not in `user:pa/ss@host`, cut at its `/`.
fn ports_are_numbers(authority: &str) -> bool {
    authority.split(',').all(|host| {
        let after_address = host.rsplit_once(']').map_or(host, |(_, rest)| rest);
        after_address
            .split_once(':')
            .is_none_or(|(_, port)| port.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// The record's kind, which is also its `event_source`: only the engine's own events (LI-1b) tell the two apart.
fn kind(run: &LineageRun) -> &'static str {
    match run {
        LineageRun::Pipeline { .. } => "pipeline",
        LineageRun::Ingest { .. } => "ingest",
        LineageRun::Refresh { .. } => "refresh",
        LineageRun::Sync { .. } => "sync",
    }
}

/// The event key up to the part. The sources are hashed always, the targets when there is more than one part: a
/// part's pairs then depend on them.
fn key_prefix(
    record: &LineageRecord,
    day: jiff::civil::Date,
    sources: &[StoredNode],
    targets: &[StoredNode],
    several_parts: bool,
) -> String {
    let run = match &record.run {
        LineageRun::Pipeline { update_id } => update_id.to_string(),
        LineageRun::Ingest { run_id } | LineageRun::Sync { run_id } => run_id.to_string(),
        LineageRun::Refresh {
            dataset_id,
            refresh_id,
        } => format!("{dataset_id}/{}", key_text(refresh_id)),
    };
    let mut hash = Sha256::new();
    for source in sources {
        hash.update(source.node.as_bytes());
        hash.update(b"\n");
    }
    if several_parts {
        for target in targets {
            hash.update(b">");
            hash.update(target.node.as_bytes());
            hash.update(b"\n");
        }
    }
    let nodes = hex(hash.finalize().as_slice());
    format!("{run}/{}/{day}/{nodes}", key_text(&record.stream))
}

/// A caller's text as one segment of an event key.
fn key_text(text: &str) -> String {
    if text.len() <= KEY_TEXT_BYTES && !text.contains(['/', '\0']) {
        text.to_owned()
    } else {
        format!("sha256-{}", sha256(text))
    }
}

fn principal_kind(kind: LineagePrincipalKind) -> &'static str {
    match kind {
        LineagePrincipalKind::Person => "person",
        LineagePrincipalKind::Service => "service",
        LineagePrincipalKind::Agent => "agent",
    }
}

fn database_error(error: sqlx::Error) -> ApiError {
    store_error(StoreError::from(error))
}

/// Whether the day has no partition. Asked before the insert, because a failed insert would take the caller's
/// transaction, and so the work itself, with it.
async fn left_out(
    conn: &mut PgConnection,
    day: jiff::civil::Date,
) -> Result<Option<LineageLeftOut>, ApiError> {
    let row = sqlx::query!(
        r#"SELECT to_regclass($1) IS NOT NULL AS "kept!",
                  $2::text::date > (now() AT TIME ZONE 'UTC')::date AS "ahead!""#,
        format!("public.lineage_events_p{}", day.strftime("%Y%m%d")),
        day.to_string(),
    )
    .fetch_one(conn)
    .await
    .map_err(database_error)?;
    Ok(match (row.kept, row.ahead) {
        (true, _) => None,
        (false, true) => Some(LineageLeftOut::ClockAhead),
        (false, false) => Some(LineageLeftOut::TooOld),
    })
}

/// The columns of the nodes of one side, as arrays.
#[derive(Default)]
struct NodeColumns {
    node: Vec<String>,
    kind: Vec<String>,
    id: Vec<Option<Uuid>>,
    branch: Vec<Option<Uuid>>,
    text: Vec<Option<String>>,
    name: Vec<Option<String>>,
}

impl NodeColumns {
    fn new(nodes: &[StoredNode]) -> Self {
        let mut columns = Self::default();
        for node in nodes {
            columns.node.push(node.node.clone());
            columns.kind.push(node.kind.to_owned());
            columns.id.push(node.id);
            columns.branch.push(node.branch);
            columns.text.push(node.text.clone());
            columns.name.push(node.name.clone());
        }
        columns
    }
}

/// Stores one part: the pairs numbered `pairs`, where pair `n` is source `n / targets` with target `n % targets`.
/// Answers how many of its events are new.
async fn store_part(
    conn: &mut PgConnection,
    head: &EventHead<'_>,
    part: usize,
    sources: &[StoredNode],
    targets: &[StoredNode],
    pairs: std::ops::Range<usize>,
) -> Result<u64, ApiError> {
    let record = head.record;
    let width = targets.len();
    let first_source = pairs.start / width;
    let last_source = (pairs.end - 1) / width;
    // Only the nodes of this part are sent. A part within one source has a run of targets, any other may have all.
    let first_target = if first_source == last_source {
        pairs.start % width
    } else {
        0
    };
    let end_target = if first_source == last_source {
        (pairs.end - 1) % width + 1
    } else {
        width
    };
    let from = NodeColumns::new(sources.get(first_source..=last_source).unwrap_or_default());
    let to = NodeColumns::new(targets.get(first_target..end_target).unwrap_or_default());
    // 1-based, as `WITH ORDINALITY` counts.
    let from_index: Vec<i64> = pairs
        .clone()
        .map(|n| ordinal(n / width - first_source))
        .collect();
    let to_index: Vec<i64> = pairs.map(|n| ordinal(n % width - first_target)).collect();
    let stored = sqlx::query!(
        r#"WITH source AS (
               SELECT * FROM unnest($1::text[], $2::text[], $3::uuid[], $4::uuid[], $5::text[], $6::text[])
                   WITH ORDINALITY AS s (node, kind, id, branch, txt, name, n)
           ), target AS (
               SELECT * FROM unnest($7::text[], $8::text[], $9::uuid[], $10::uuid[], $11::text[], $12::text[])
                   WITH ORDINALITY AS t (node, kind, id, branch, txt, name, n)
           ), pair AS (
               SELECT * FROM unnest($13::bigint[], $14::bigint[]) WITH ORDINALITY AS p (s, t, n)
           ), event AS (
               INSERT INTO lineage_events
                   (org_id, workspace_id, id, at, day, kind, event_source, event_key,
                    source_node, source_kind, source_id, source_branch_id, source_text, source_name,
                    target_node, target_kind, target_id, target_branch_id, target_text, target_name,
                    principal_id, principal_kind, job_id, job_run_id, pipeline_id, is_copy)
               SELECT $15, $16, gen_random_uuid(), $17::text::timestamptz, $18::text::timestamptz, $19, $19, $20,
                      source.node, source.kind, source.id, source.branch, source.txt, source.name,
                      target.node, target.kind, target.id, target.branch, target.txt, target.name,
                      $21, $22, $23, $24, $25, $26
               FROM pair JOIN source ON source.n = pair.s JOIN target ON target.n = pair.t
               ORDER BY pair.n
               ON CONFLICT DO NOTHING
               RETURNING *
           )
           INSERT INTO lineage_edges AS e
               (org_id, workspace_id, source_node, target_node, kind,
                source_kind, source_id, source_branch_id, source_text, source_name,
                target_kind, target_id, target_branch_id, target_text, target_name,
                first_seen_at, last_seen_at, event_count, last_event_id, last_principal_id)
           SELECT org_id, workspace_id, source_node, target_node, kind,
                  source_kind, source_id, source_branch_id, source_text, source_name,
                  target_kind, target_id, target_branch_id, target_text, target_name,
                  at, at, 1, id, principal_id
           FROM event
           ORDER BY source_node COLLATE "C", target_node COLLATE "C"
           ON CONFLICT (org_id, workspace_id, source_node, target_node, kind) DO UPDATE SET
               first_seen_at = least(e.first_seen_at, excluded.first_seen_at),
               last_seen_at = greatest(e.last_seen_at, excluded.last_seen_at),
               event_count = e.event_count + 1,
               last_event_id = CASE WHEN excluded.last_seen_at >= e.last_seen_at
                                    THEN excluded.last_event_id ELSE e.last_event_id END,
               last_principal_id = CASE WHEN excluded.last_seen_at >= e.last_seen_at
                                        THEN excluded.last_principal_id ELSE e.last_principal_id END,
               source_name = CASE WHEN excluded.last_seen_at >= e.last_seen_at
                                  THEN coalesce(excluded.source_name, e.source_name)
                                  ELSE coalesce(e.source_name, excluded.source_name) END,
               target_name = CASE WHEN excluded.last_seen_at >= e.last_seen_at
                                  THEN coalesce(excluded.target_name, e.target_name)
                                  ELSE coalesce(e.target_name, excluded.target_name) END"#,
        &from.node,
        &from.kind,
        &from.id as &[Option<Uuid>],
        &from.branch as &[Option<Uuid>],
        &from.text as &[Option<String>],
        &from.name as &[Option<String>],
        &to.node,
        &to.kind,
        &to.id as &[Option<Uuid>],
        &to.branch as &[Option<Uuid>],
        &to.text as &[Option<String>],
        &to.name as &[Option<String>],
        &from_index,
        &to_index,
        record.org,
        record.workspace,
        head.at,
        head.day,
        head.kind,
        format!("{}/{part}", head.key),
        record.principal_id,
        principal_kind(record.principal_kind),
        record.job_id,
        record.job_run_id,
        record.pipeline_id,
        head.is_copy,
    )
    .execute(&mut *conn)
    .await
    .map_err(database_error)?;
    if !head.is_copy {
        // The same pairs as above. The rows are locked by the upsert of this transaction, so no order is needed.
        sqlx::query(
            "UPDATE lineage_edges AS e SET has_original = true \
             FROM unnest($3::bigint[], $4::bigint[]) AS p (s, t) \
             JOIN unnest($5::text[]) WITH ORDINALITY AS f (node, n) ON f.n = p.s \
             JOIN unnest($6::text[]) WITH ORDINALITY AS g (node, n) ON g.n = p.t \
             WHERE e.org_id = $1 AND e.workspace_id = $2 AND e.source_node = f.node AND e.target_node = g.node \
               AND e.kind = $7 AND NOT e.has_original",
        )
        .bind(record.org)
        .bind(record.workspace)
        .bind(&from_index)
        .bind(&to_index)
        .bind(&from.node)
        .bind(&to.node)
        .bind(head.kind)
        .execute(conn)
        .await
        .map_err(database_error)?;
    }
    Ok(stored.rows_affected())
}

fn ordinal(index: usize) -> i64 {
    i64::try_from(index).map_or(i64::MAX, |index| index.saturating_add(1))
}

/// A source of lineage: a part of the product that writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LineageSource {
    /// The engine's own events: SQL, and what runs through it, dbt included.
    Engine,
    /// The pipelines.
    Pipeline,
    /// Ingest.
    Ingest,
    /// The definitions of views.
    View,
    /// Syncs out to other systems.
    Sync,
}

impl LineageSource {
    /// The sources that every reader names when they are missing. [`Self::Sync`] is not one of them: an install
    /// without syncs has nothing to miss.
    const EXPECTED: [Self; 4] = [Self::Engine, Self::Pipeline, Self::Ingest, Self::View];

    /// Its name in the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::Pipeline => "pipeline",
            Self::Ingest => "ingest",
            Self::View => "view",
            Self::Sync => "sync",
        }
    }

    fn from_stored(text: &str) -> Option<Self> {
        [
            Self::Engine,
            Self::Pipeline,
            Self::Ingest,
            Self::View,
            Self::Sync,
        ]
        .into_iter()
        .find(|source| source.as_str() == text)
    }
}

/// A source that is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoveredSource {
    /// The source.
    pub source: LineageSource,
    /// Since when, for this workspace.
    pub since: Timestamp,
}

/// What a workspace's lineage covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageCoverage {
    /// The sources that are recorded, in the order of [`LineageSource`].
    pub recorded: Vec<CoveredSource>,
    /// The sources that are not.
    pub not_recorded: Vec<LineageSource>,
}

impl LineageCoverage {
    /// What a page of lineage says about its gap; `None` while the engine's events are recorded.
    #[must_use]
    pub fn note(&self) -> Option<&'static str> {
        self.not_recorded
            .contains(&LineageSource::Engine)
            .then_some("SQL and dbt: not recorded")
    }
}

/// Says that this version records `source`. Called by the source's writer at each start; the first call counts.
///
/// # Errors
///
/// The database's, as an [`ApiError`].
pub async fn register_writer(
    conn: &mut PgConnection,
    source: LineageSource,
) -> Result<(), ApiError> {
    sqlx::query!(
        "INSERT INTO lineage_writers (source) VALUES ($1) ON CONFLICT DO NOTHING",
        source.as_str(),
    )
    .execute(conn)
    .await
    .map_err(database_error)?;
    Ok(())
}

/// What the lineage of a workspace covers, in a transaction of that workspace. A source counts from its first start
/// on this install or from the workspace's creation, whichever is later.
///
/// # Errors
///
/// The database's, as an [`ApiError`]; [`ErrorCode::Internal`] for a stored value that this version does not know how
/// to read.
pub async fn coverage(
    conn: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
) -> Result<LineageCoverage, ApiError> {
    let rows = sqlx::query!(
        r#"SELECT l.source,
                  (extract(epoch FROM greatest(l.since, w.created_at)) * 1000000)::bigint AS "since!"
           FROM lineage_writers l, workspaces w
           WHERE w.org_id = $1 AND w.id = $2"#,
        org,
        workspace,
    )
    .fetch_all(conn)
    .await
    .map_err(database_error)?;
    let mut recorded = Vec::with_capacity(rows.len());
    for row in rows {
        // A newer version's source, after a rollback: this one cannot name it.
        let Some(source) = LineageSource::from_stored(&row.source) else {
            continue;
        };
        let since = Timestamp::from_microsecond(row.since).map_err(|_| {
            ApiError::new(ErrorCode::Internal, "The request could not be completed.")
                .with_cause("a stored time is out of range")
        })?;
        recorded.push(CoveredSource { source, since });
    }
    recorded.sort_by_key(|covered| covered.source);
    let not_recorded = LineageSource::EXPECTED
        .into_iter()
        .filter(|source| !recorded.iter().any(|covered| covered.source == *source))
        .collect();
    Ok(LineageCoverage {
        recorded,
        not_recorded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(object: LineageObject) -> LineageNode {
        LineageNode {
            object,
            branch_id: None,
            name_at_time: None,
        }
    }

    #[test]
    fn an_address_keeps_no_secret() {
        for (url, stored) in [
            ("s3://bucket/a/b.csv", "s3://bucket/a/b.csv"),
            ("s3://bucket/a#1/b.csv", "s3://bucket/a#1/b.csv"),
            ("https://h/x.csv?X-Amz-Signature=s", "https://h/x.csv"),
            ("https://h/x.csv#token=s", "https://h/x.csv"),
            ("HTTPS://user:pw@h:8443/x@y", "HTTPS://h:8443/x@y"),
            ("sftp://us@er:p@h", "sftp://h"),
            (
                "abfss://data@acct.dfs.core.windows.net/x",
                "abfss://data@acct.dfs.core.windows.net/x",
            ),
            (
                "abfss://user:pw@acct.dfs.core.windows.net/x",
                "abfss://acct.dfs.core.windows.net/x",
            ),
            ("/local/file?sig=s", "/local/file"),
            ("sftp://user:pa?ss@h/x", "sftp://"),
            ("https://user:pa#ss@h/x", "https://"),
            ("sftp://user:pa/ss@h/x", "sftp://"),
            ("sftp://user:12/ss@h/x", "sftp://"),
            ("sftp://user:12/ss?x@h", "sftp://"),
            ("f?token=abc://x", "f"),
            ("https://h/x@y", "https://h/x@y"),
            ("https://h?sig=a@b", "https://"),
            ("https://h:8443?sig=s", "https://h:8443"),
            ("kafka://h1:9092,h2:9092/t", "kafka://h1:9092,h2:9092/t"),
            ("http://[::1]:80/x", "http://[::1]:80/x"),
        ] {
            assert_eq!(without_secrets(url), stored, "{url}");
        }
    }

    #[test]
    fn a_node_is_its_parts_and_not_its_name() {
        let id = Uuid::from_u128(7);
        let table = StoredNode::new(&LineageNode {
            object: LineageObject::Table { object_id: id },
            branch_id: None,
            name_at_time: Some("main.sales.orders".to_owned()),
        });
        assert_eq!(table.node, format!("table:{id}"));
        assert_eq!(table.name.as_deref(), Some("main.sales.orders"));

        let branch = StoredNode::new(&LineageNode {
            branch_id: Some(Uuid::from_u128(8)),
            ..node(LineageObject::Table { object_id: id })
        });
        assert_eq!(branch.node, format!("table:{id}@{}", Uuid::from_u128(8)));

        let volume = |prefix: &str| {
            StoredNode::new(&node(LineageObject::Volume {
                object_id: id,
                path_prefix: prefix.to_owned(),
            }))
        };
        assert_eq!(volume("/").node, format!("volume:{id}"));
        assert_eq!(volume("in/2026/"), volume("in/2026"));
        assert_ne!(volume("in").node, volume("out").node);
    }

    #[test]
    fn a_long_text_is_cut_for_display_but_not_in_the_identity() {
        let outside = |end: &str| {
            StoredNode::new(&node(LineageObject::Outside {
                connection_id: Uuid::from_u128(1),
                remote_name: format!("{}{end}", "é".repeat(TEXT_CHARS)),
            }))
        };
        let (a, b) = (outside("a"), outside("b"));
        assert_eq!(a.text, b.text);
        assert_ne!(a.node, b.node);
        assert!(a.node.len() <= 200);
        let nul = StoredNode::new(&node(LineageObject::Path {
            redacted_url: "s3://b/a\0b".to_owned(),
        }));
        assert_eq!(nul.text.as_deref(), Some("s3://b/a\u{fffd}b"));
    }

    #[test]
    fn a_node_named_twice_keeps_one_name_in_any_order() {
        let named = |name: Option<&str>| LineageNode {
            name_at_time: name.map(str::to_owned),
            ..node(LineageObject::Table {
                object_id: Uuid::from_u128(1),
            })
        };
        let there = stored_nodes(&[named(Some("b")), named(None), named(Some("a"))]);
        let back = stored_nodes(&[named(Some("a")), named(None), named(Some("b"))]);
        assert_eq!(there, back);
        assert_eq!(there.len(), 1);
        assert_eq!(there.first().and_then(|n| n.name.as_deref()), Some("a"));
    }

    #[test]
    fn a_callers_text_cannot_add_a_segment_to_the_key() {
        assert_eq!(key_text("orders"), "orders");
        assert!(key_text("a/b").starts_with("sha256-"));
        assert!(key_text(&"x".repeat(129)).starts_with("sha256-"));
        assert_ne!(key_text("a/b"), key_text("a/c"));
    }
}
