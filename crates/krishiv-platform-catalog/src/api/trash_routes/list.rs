// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `GET /dropped`, "Recently deleted" (`catalog.md` §10): the rows of the trash the caller sees, by the rule `:undrop`
//! and `:purge` answer `404` by ([`Dropped::shown_to`]).
//!
//! The statement keeps the rows the caller owns or dropped (all of them for a workspace admin), so only a row the
//! caller dropped is asked about a second time: whether they may still drop it. The rows are read in rounds of
//! [`ROUND_ROWS`], at most [`ROUNDS`] a page. A page that ends there is short, perhaps empty, and has a token that
//! goes on after the last row read, so a list is never cut off.
//!
//! It takes no lock: nothing is written on what it answers, and a list must not wait for a running drop.

use std::collections::BTreeMap;

use axum::extract::RawQuery;

use krishiv_platform_api::{ApiQuery, page, time_text};
use krishiv_platform_types::{PageSize, PageToken};
use serde::Deserialize;
use serde_json::Value;

use super::{
    ApiError, ApiRouter, Caller, Dropped, Extension, FieldProblem, HttpError, IntoResponse,
    MountError, Path, Stop, TenantTx, Timestamp, TrashRoutes, Uuid, dotted, routes, signed_in,
    workspace_of,
};
use crate::Name;
use crate::api::wire::{DroppedList, DroppedObject};
use crate::trash::OPEN_EDITION_PERIOD;

/// The rows one round reads.
const ROUND_ROWS: usize = 250;
/// The rounds of one page.
const ROUNDS: usize = 4;

/// `?kind=&within=&parent=&name=&page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DroppedQuery {
    kind: Option<String>,
    within: Option<String>,
    parent: Option<String>,
    name: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// The query's filters, read.
struct Filters {
    kind: Option<String>,
    within: Option<Uuid>,
    parent: Option<Uuid>,
    /// The name's key; `Some(None)` is a name no row can have.
    name: Option<Option<String>>,
}

/// The key a token resumes after: `deleted_at` in microseconds since the epoch, and the id.
type After = (i64, Uuid);

/// One row of [`ROWS`].
#[derive(sqlx::FromRow)]
struct Row {
    kind: String,
    id: Uuid,
    deleted_at: i64,
    purge_after: i64,
    deleted_by: Option<Uuid>,
    version: i64,
    parent_dropped: bool,
    within: Option<Uuid>,
    c_id: Uuid,
    c_owner: Uuid,
    c_name: String,
    s_id: Option<Uuid>,
    s_owner: Option<Uuid>,
    s_name: Option<String>,
    o_owner: Option<Uuid>,
    o_name: Option<String>,
}

/// What the page's rows are counted to hold.
#[derive(sqlx::FromRow)]
struct Facts {
    id: Uuid,
    children: i64,
    purge_rows: i64,
    purge_bytes: i64,
    name_taken: bool,
}

/// `$n` microseconds since the epoch as a `timestamptz`, exactly.
macro_rules! at {
    ($n:literal) => {
        concat!(
            "(timestamptz 'epoch' + $",
            $n,
            "::bigint * interval '1 microsecond')"
        )
    };
}

/// The conditions on a row `$t` whose kind is `$kind`, parent `$parent` and cascade's root `$within`, and the order
/// of the list. `$1` organization, `$2` workspace, `$3` now, `$4` the caller is an admin, `$5` the caller, `$6` kind,
/// `$7` within, `$8` parent, `$9` name key, `$10` and `$11` the key to go on after, `$12` the most rows. Without
/// within, parent and name only the roots.
macro_rules! listed {
    ($t:literal, $kind:literal, $parent:literal, $within:literal) => {
        concat!(
            " WHERE ",
            $t,
            ".org_id = $1 AND ",
            $t,
            ".workspace_id = $2 AND ",
            $t,
            ".deleted_at IS NOT NULL AND ",
            $t,
            ".purge_after > ",
            at!("3"),
            " AND ($4 OR ",
            $t,
            ".owner_id = $5 OR ",
            $t,
            ".deleted_by = $5)",
            " AND ($6::text IS NULL OR ",
            $kind,
            " = $6)",
            " AND ($7::uuid IS NULL OR ",
            $within,
            " = $7)",
            " AND ($8::uuid IS NULL OR ",
            $parent,
            " = $8)",
            " AND ($9::text IS NULL OR ",
            $t,
            ".name_key = $9)",
            " AND ($7 IS NOT NULL OR $8 IS NOT NULL OR $9 IS NOT NULL OR ",
            $within,
            " IS NULL)",
            " AND ($10::bigint IS NULL OR ",
            $t,
            ".deleted_at < ",
            at!("10"),
            " OR (",
            $t,
            ".deleted_at = ",
            at!("10"),
            " AND ",
            $t,
            ".id > $11::uuid))",
            " ORDER BY ",
            $t,
            ".deleted_at DESC, ",
            $t,
            ".id LIMIT $12"
        )
    };
}

/// The columns of `$t` every level has.
macro_rules! common {
    ($t:literal) => {
        concat!(
            $t,
            ".id, (extract(epoch FROM ",
            $t,
            ".deleted_at) * 1000000)::bigint AS deleted_at, ",
            "(extract(epoch FROM ",
            $t,
            ".purge_after) * 1000000)::bigint AS purge_after, ",
            $t,
            ".deleted_by, ",
            $t,
            ".version, "
        )
    };
}

/// The trash's rows in the list's order. A row went with a `CASCADE` when the row above it has its `deleted_at`.
const ROWS: &str = concat!(
    "(SELECT 'catalog' AS kind, ",
    common!("c"),
    "false AS parent_dropped, NULL::uuid AS within, c.id AS c_id, c.owner_id AS c_owner, c.name AS c_name, \
     NULL::uuid AS s_id, NULL::uuid AS s_owner, NULL::text AS s_name, NULL::uuid AS o_owner, NULL::text AS o_name \
     FROM catalogs c",
    listed!("c", "'catalog'", "NULL::uuid", "NULL::uuid"),
    ") UNION ALL (SELECT 'schema', ",
    common!("s"),
    "c.deleted_at IS NOT NULL, CASE WHEN c.deleted_at = s.deleted_at THEN c.id END, c.id, c.owner_id, c.name, \
     s.id, s.owner_id, s.name, NULL::uuid, NULL::text \
     FROM schemas s JOIN catalogs c ON c.id = s.catalog_id",
    listed!(
        "s",
        "'schema'",
        "s.catalog_id",
        "CASE WHEN c.deleted_at = s.deleted_at THEN c.id END"
    ),
    ") UNION ALL (SELECT o.kind, ",
    common!("o"),
    "s.deleted_at IS NOT NULL, \
     CASE WHEN s.deleted_at = o.deleted_at THEN CASE WHEN c.deleted_at = o.deleted_at THEN c.id ELSE s.id END END, \
     c.id, c.owner_id, c.name, s.id, s.owner_id, s.name, o.owner_id, o.name \
     FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id",
    listed!(
        "o",
        "o.kind",
        "o.schema_id",
        "CASE WHEN s.deleted_at = o.deleted_at THEN CASE WHEN c.deleted_at = o.deleted_at THEN c.id ELSE s.id END END"
    ),
    ") ORDER BY deleted_at DESC, id LIMIT $12"
);

/// [`Facts`] of the rows `$1`. The rows and bytes are what `Trash::request_purge` would count: everything under the
/// row, since nothing under a row in the trash is live.
const FACTS: &str = "\
    SELECT c.id, count(o.id) FILTER (WHERE o.deleted_at = c.deleted_at) AS children, \
           1 + count(DISTINCT s.id) + count(o.id) AS purge_rows, \
           coalesce(sum(t.stored_bytes), 0)::bigint AS purge_bytes, \
           EXISTS (SELECT 1 FROM catalogs l WHERE l.org_id = c.org_id AND l.workspace_id = c.workspace_id \
                     AND l.name_key = c.name_key AND l.deleted_at IS NULL) AS name_taken \
    FROM catalogs c \
    LEFT JOIN schemas s ON s.org_id = c.org_id AND s.workspace_id = c.workspace_id AND s.catalog_id = c.id \
    LEFT JOIN objects o ON o.org_id = s.org_id AND o.workspace_id = s.workspace_id AND o.schema_id = s.id \
    LEFT JOIN tables t ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
    WHERE c.id = ANY($1) GROUP BY c.org_id, c.workspace_id, c.id, c.name_key, c.deleted_at \
    UNION ALL \
    SELECT s.id, count(o.id) FILTER (WHERE o.deleted_at = s.deleted_at), 1 + count(o.id), \
           coalesce(sum(t.stored_bytes), 0)::bigint, \
           EXISTS (SELECT 1 FROM schemas l WHERE l.org_id = s.org_id AND l.workspace_id = s.workspace_id \
                     AND l.catalog_id = s.catalog_id AND l.name_key = s.name_key AND l.deleted_at IS NULL) \
    FROM schemas s \
    LEFT JOIN objects o ON o.org_id = s.org_id AND o.workspace_id = s.workspace_id AND o.schema_id = s.id \
    LEFT JOIN tables t ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
    WHERE s.id = ANY($1) GROUP BY s.org_id, s.workspace_id, s.id, s.catalog_id, s.name_key, s.deleted_at \
    UNION ALL \
    SELECT o.id, 0, 1, coalesce(t.stored_bytes, 0)::bigint, \
           EXISTS (SELECT 1 FROM objects l WHERE l.org_id = o.org_id AND l.workspace_id = o.workspace_id \
                     AND l.schema_id = o.schema_id AND l.ns_class = o.ns_class AND l.name_key = o.name_key \
                     AND l.deleted_at IS NULL) \
    FROM objects o \
    LEFT JOIN tables t ON t.org_id = o.org_id AND t.workspace_id = o.workspace_id AND t.object_id = o.id \
    WHERE o.id = ANY($1)";

impl Row {
    /// The row as the trash's other routes read it.
    fn dropped(&self) -> Result<Dropped, ApiError> {
        Dropped::new(
            &self.kind,
            (self.c_id, self.c_owner, self.c_name.clone()),
            self.s_id.zip(self.s_owner).zip(self.s_name.clone()),
            self.o_owner.zip(self.o_name.clone()),
            self.id,
            self.deleted_by,
            self.version,
        )
    }
}

impl TrashRoutes {
    async fn list(
        &self,
        caller: Caller,
        workspace: Uuid,
        raw: Option<&str>,
        query: DroppedQuery,
    ) -> Result<DroppedList, Stop> {
        let now = self.clock.now();
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let text = page::filters_of(raw);
        let mut after = query
            .page_token
            .as_ref()
            .map(|token| after_of(&page::decode(token, &text, now)?))
            .transpose()?;
        let filters = Filters::new(query)?;

        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        let rights = self
            .gate
            .rights_unlocked(&mut tx, &caller, workspace)
            .await?
            .ok_or_else(ApiError::not_found)?;
        let mut kept: Vec<(Row, Dropped)> = Vec::new();
        let mut ended = matches!(filters.name, Some(None));
        // The last row of a full page: its token holds that one, and needs another visible row behind it.
        let mut last = None;
        'page: for _ in 0..ROUNDS {
            if ended {
                break;
            }
            let mut round = rows(
                &mut tx,
                &caller,
                workspace,
                rights.admin(),
                &filters,
                after,
                now,
            )
            .await?;
            // One row past the round says whether the list goes on.
            ended = round.len() <= ROUND_ROWS;
            round.truncate(ROUND_ROWS);
            for row in round {
                after = Some((row.deleted_at, row.id));
                let dropped = row.dropped()?;
                if !dropped.shown_to(&caller, rights.as_ref()) {
                    continue;
                }
                if kept.len() == size {
                    ended = false;
                    break 'page;
                }
                kept.push((row, dropped));
                if kept.len() == size {
                    last = after;
                }
            }
        }

        let ids: Vec<Uuid> = kept.iter().map(|(row, _)| row.id).collect();
        let facts: Vec<Facts> = sqlx::query_as(FACTS).bind(&ids).fetch_all(&mut *tx).await?;
        let mut facts: BTreeMap<Uuid, Facts> = facts.into_iter().map(|f| (f.id, f)).collect();
        let grants = self
            .gate
            .direct_grants(&mut tx, &caller, workspace, &ids)
            .await?;
        let droppers: Vec<Uuid> = kept.iter().filter_map(|(row, _)| row.deleted_by).collect();
        let names = self.gate.names(&mut tx, &droppers).await?;
        tx.commit().await?;

        let mut items = Vec::with_capacity(kept.len());
        for (row, dropped) in kept {
            // Purged by the sweeper since the round that read it.
            let (Some(f), Some(kind)) = (facts.remove(&row.id), dropped.kind()) else {
                continue;
            };
            items.push(DroppedObject {
                id: row.id.to_string(),
                kind,
                name: dotted(&dropped.names),
                parent_id: dropped.parent().map(|p| p.id.to_string()),
                parent_dropped: row.parent_dropped,
                dropped_at: time_text(row.deleted_at)?,
                dropped_by: row.deleted_by.map(|by| by.to_string()),
                dropped_by_name: row.deleted_by.and_then(|by| names.get(&by).cloned()),
                purge_after: time_text(row.purge_after)?,
                within: row.within.map(|w| w.to_string()),
                children: f.children,
                purge_rows: f.purge_rows,
                purge_bytes: f.purge_bytes,
                grants: grants.get(&row.id).copied().unwrap_or(0),
                name_taken: f.name_taken,
            });
        }
        let next = last.or(after).filter(|_| !ended).map(|(at, id)| {
            let key = vec![Value::from(at), Value::String(id.to_string())];
            page::encode(key, &text, now).as_str().to_owned()
        });
        Ok(DroppedList {
            items,
            next_page_token: next,
            retention_days: OPEN_EDITION_PERIOD.as_hours() / 24,
        })
    }
}

/// One round: the rows after `after`, one more than [`ROUND_ROWS`] at most.
async fn rows(
    tx: &mut TenantTx,
    caller: &Caller,
    workspace: Uuid,
    admin: bool,
    filters: &Filters,
    after: Option<After>,
    now: Timestamp,
) -> Result<Vec<Row>, Stop> {
    Ok(sqlx::query_as(ROWS)
        .bind(caller.org_id)
        .bind(workspace)
        .bind(now.as_microsecond())
        .bind(admin)
        .bind(caller.principal_id)
        .bind(&filters.kind)
        .bind(filters.within)
        .bind(filters.parent)
        .bind(filters.name.as_ref().and_then(Option::as_deref))
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(i64::try_from(ROUND_ROWS + 1).unwrap_or(i64::MAX))
        .fetch_all(&mut **tx)
        .await?)
}

impl Filters {
    fn new(query: DroppedQuery) -> Result<Self, ApiError> {
        if query
            .kind
            .as_deref()
            .is_some_and(|k| !routes::DROPPED_KINDS.contains(&k))
        {
            return Err(refused("kind", "is not a kind the trash holds"));
        }
        Ok(Self {
            kind: query.kind,
            within: id("within", query.within.as_deref())?,
            parent: id("parent", query.parent.as_deref())?,
            name: query.name.map(|n| Name::lookup(&n).map(|n| n.key)),
        })
    }
}

fn id(field: &str, value: Option<&str>) -> Result<Option<Uuid>, ApiError> {
    value
        .map(|v| Uuid::try_parse(v).map_err(|_| refused(field, "is not an id")))
        .transpose()
}

fn refused(field: &str, problem: &str) -> ApiError {
    ApiError::invalid_fields(
        "The list's query is not valid.",
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

/// The key of a token; one this list did not write is refused, also when its time is out of range.
fn after_of(key: &[Value]) -> Result<After, ApiError> {
    let at = key
        .first()
        .and_then(Value::as_i64)
        .filter(|at| Timestamp::from_microsecond(*at).is_ok());
    let id = key
        .get(1)
        .and_then(Value::as_str)
        .and_then(|id| Uuid::try_parse(id).ok());
    at.zip(id)
        .filter(|_| key.len() == 2)
        .ok_or_else(|| refused("page_token", "is not valid"))
}

/// Mounts the list on `router`.
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    trash: &TrashRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let trash = trash.clone();
    router.mount(
        &routes::DROPPED,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<DroppedQuery>| async move {
            let caller = signed_in(caller).map_err(HttpError)?;
            let workspace = workspace_of(&ws).map_err(HttpError)?;
            match trash.list(caller, workspace, raw.as_deref(), query).await {
                Ok(list) => Ok(axum::Json(list).into_response()),
                Err(Stop::Answer(e) | Stop::Denied { error: e, .. }) => Err(HttpError(e)),
            }
        },
    )
}
