// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/w/{ws}/shared?direction=with_me|by_me&kind=` ([`grants::SHARED`], `api.md` section 1a's
//! visible-set rule).
//!
//! **The rows.** A list over the workspace's `grants`: `with_me` the rows whose grantee is the caller or a team of
//! the caller, `by_me` the rows with `granted_by` the caller; `kind` keeps only objects of that kind (a word of
//! [`Kind`], else `400` on `kind`). The order is `(granted_at, id)`, oldest first; the token holds the last
//! returned row's key, never a hidden row's.
//!
//! **Visibility.** Each item names its object's name, read through the kind's [`ObjectPath::listed`] (one call a
//! kind a round). A row is left out when its object has no resolver, no longer exists, or the caller cannot see it
//! (the decision of `USE` on its path is `hidden`, or the caller is not active). The route reads candidates in
//! rounds of [`ROUND`], at most [`ROUNDS`] a page, until the page is full or the candidates end; when the bound is
//! reached first the page ends with no token and `truncated: true`. A full page always carries a token (the next
//! page may be empty), so no answer's length, order or token depends on hidden rows below the bound.
//!
//! **Statements** *(mine)*: per round one read of the candidates, one `listed` read per kind among them and the
//! decision's batch read; then one read of the principals named. `api.md` section 1a's count of 2 a round holds
//! for a page whose candidates are of one kind once the decision's batch read takes the grants of the caller on
//! the candidates' paths (it does today) and the statement test of section 8 is written for this route.

use std::collections::{BTreeSet, HashMap};

use axum::Extension;
use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiQuery, ApiRouter, Caller, HttpError, MountError, page};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, FieldProblem, GrantId, PageSize, PageToken, PlatformId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::decide::failure;
use crate::decision::{Kind, Node, Outcome, Verb};
use crate::grant_read::{principal_refs, teams_of};
use crate::grant_routes::{GrantRoutes, Listed, ObjectPath, problem, signed_in, workspace_of};
use crate::grants::{self, Shared, SharedPage};
use crate::read::decide_many;
use crate::write::time_text;

/// Candidates read a round, whatever the page size (`api.md` section 1a, Fable delta c0850ffd9 finding 4 (a)).
pub const ROUND: i64 = 250;
/// Rounds a page at most: the scan's bound is `ROUND * ROUNDS` = 1,000 candidates.
pub const ROUNDS: usize = 4;
/// [`ROUND`] as a length.
const ROUND_ROWS: usize = 250;

/// Whose rows: shared with the caller, or by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    WithMe,
    ByMe,
}

/// `?direction=&kind=&page_size=&page_token=`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedQuery {
    direction: Direction,
    kind: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// A candidate row: `(id, object_type, object_id, verb, kind, grantee_id, granted_by, granted_at,
/// expires_at)`, the end in microseconds since the epoch.
type Candidate = (
    Uuid,
    String,
    String,
    String,
    String,
    Uuid,
    Uuid,
    String,
    Option<i64>,
);

/// The key a token resumes after: `(granted_at, id)`.
pub(crate) type After = (String, Uuid);

pub(crate) fn bad_token() -> ApiError {
    ApiError::invalid_fields(
        "The page token is not one this server wrote.",
        vec![FieldProblem {
            field: "page_token".to_owned(),
            problem: "is not valid".to_owned(),
        }],
    )
}

pub(crate) fn after_of(key: &[Value]) -> Result<After, ApiError> {
    let at = key.first().and_then(Value::as_str).map(str::to_owned);
    let id = key
        .get(1)
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    match (at, id) {
        (Some(at), Some(id)) => Ok((at, id)),
        _ => Err(bad_token()),
    }
}

impl GrantRoutes {
    /// `GET …/shared` (module doc).
    async fn shared(
        &self,
        caller: Caller,
        ws: &str,
        raw: Option<&str>,
        query: SharedQuery,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let kind = query
            .kind
            .as_deref()
            .map(|k| {
                Kind::from_word(k).ok_or_else(|| {
                    ApiError::invalid_fields(
                        "The kind is not one this server knows.",
                        vec![problem("kind", "is not an object kind")],
                    )
                })
            })
            .transpose()?;
        let filters = page::filters_of(raw);
        let mut after = match &query.page_token {
            None => None,
            Some(token) => Some(after_of(&page::decode(
                token,
                &filters,
                jiff::Timestamp::now(),
            )?)?),
        };

        let mut tx = self.begin(caller, workspace).await?;
        let mut parties: Vec<Uuid> = vec![caller.principal_id];
        if query.direction == Direction::WithMe {
            parties.extend(
                teams_of(&mut tx, caller.principal_id)
                    .await
                    .map_err(|e| failure(&e))?,
            );
        }

        let mut kept: Vec<(Candidate, Listed)> = Vec::new();
        let mut full = false;
        let mut ended = false;
        for _ in 0..ROUNDS {
            let round = candidates(
                &mut tx,
                workspace,
                query.direction,
                &parties,
                kind,
                after.as_ref(),
            )
            .await
            .map_err(|e| failure(&e))?;
            // One row past the round says whether the candidates go on.
            let mut round = round;
            let more = round.len() > ROUND_ROWS;
            round.truncate(ROUND_ROWS);
            let objects: Vec<(&str, &str)> =
                round.iter().map(|r| (r.1.as_str(), r.2.as_str())).collect();
            let visible = self.visible(caller, workspace, &objects).await?;
            for (row, listed) in round.into_iter().zip(visible) {
                after = Some((row.7.clone(), row.0));
                if let Some(listed) = listed {
                    kept.push((row, listed));
                    if kept.len() == size {
                        full = true;
                        break;
                    }
                }
            }
            if full {
                break;
            }
            if !more {
                ended = true;
                break;
            }
        }

        let named: BTreeSet<Uuid> = kept.iter().flat_map(|(r, _)| [r.5, r.6]).collect();
        let refs = principal_refs(&mut tx, &named)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;

        let mut items = Vec::with_capacity(kept.len());
        for ((id, _, _, verb, verb_kind, grantee, granted_by, granted_at, ends), listed) in kept {
            let (Some(grantee), Some(granted_by)) =
                (refs.get(&grantee).cloned(), refs.get(&granted_by).cloned())
            else {
                return Err(failure(&StoreError::Schema(
                    "a grant row names no principal".to_owned(),
                )));
            };
            let object = listed
                .path
                .last()
                .map(crate::grant_read::Named::object)
                .unwrap_or_default();
            items.push(Shared {
                id: GrantId::from_uuid(id),
                object,
                name: listed.name,
                verb,
                kind: verb_kind,
                grantee,
                granted_by,
                granted_at,
                expires_at: ends.map(time_text).transpose().map_err(|e| failure(&e))?,
            });
        }
        let next_page_token = if full {
            items.last().map(|last| {
                page::encode(
                    vec![
                        Value::String(last.granted_at.clone()),
                        Value::String(last.id.as_uuid().to_string()),
                    ],
                    &filters,
                    jiff::Timestamp::now(),
                )
            })
        } else {
            None
        };
        let answer = SharedPage {
            items,
            next_page_token,
            truncated: !full && !ended,
        };
        Ok((StatusCode::OK, axum::Json(answer)).into_response())
    }

    /// The listed object of each `(kind word, id)` of `objects` the caller can see, `None` for the rest (module
    /// doc): one `listed` read per kind and one batch decision of `USE`. Also the tag assignment list's filter.
    pub(crate) async fn visible(
        &self,
        caller: Caller,
        workspace: Uuid,
        objects: &[(&str, &str)],
    ) -> Result<Vec<Option<Listed>>, ApiError> {
        let mut by_kind: HashMap<Kind, Vec<usize>> = HashMap::new();
        for (at, (kind, _)) in objects.iter().enumerate() {
            if let Some(kind) = Kind::from_word(kind) {
                by_kind.entry(kind).or_default().push(at);
            }
        }
        let mut listed: Vec<Option<Listed>> = vec![None; objects.len()];
        for (kind, at) in by_kind {
            let Some(resolver) = self.resolver(kind) else {
                continue;
            };
            let ids: Vec<String> = at.iter().map(|&i| objects[i].1.to_owned()).collect();
            let read = read_listed(resolver.as_ref(), self, caller.org_id, workspace, &ids).await?;
            for (i, one) in at.into_iter().zip(read) {
                listed[i] = one.filter(|l| {
                    l.path
                        .first()
                        .is_some_and(|n| n.node == crate::check::workspace_node(workspace))
                });
            }
        }
        let paths: Vec<Vec<Node>> = listed
            .iter()
            .flatten()
            .map(|l| l.path.iter().map(|n| n.node.clone()).collect())
            .collect();
        let slices: Vec<&[Node]> = paths.iter().map(Vec::as_slice).collect();
        let decided = if slices.is_empty() {
            Vec::new()
        } else {
            decide_many(
                self.store(),
                caller.org_id,
                workspace,
                caller.principal_id,
                Verb::Use,
                &slices,
            )
            .await
            .map_err(|e| failure(&e))?
        };
        let mut outcomes = decided.into_iter();
        Ok(listed
            .into_iter()
            .map(|l| {
                let l = l?;
                match outcomes.next().map(|d| d.outcome) {
                    Some(Outcome::Allowed | Outcome::Denied) => Some(l),
                    _ => None,
                }
            })
            .collect())
    }
}

async fn read_listed(
    resolver: &dyn ObjectPath,
    routes: &GrantRoutes,
    org: Uuid,
    workspace: Uuid,
    ids: &[String],
) -> Result<Vec<Option<Listed>>, ApiError> {
    let mut read = resolver
        .listed(routes.store(), org, workspace, ids)
        .await
        .map_err(|e| failure(&e))?;
    read.resize(ids.len(), None);
    Ok(read)
}

/// One round of candidates after `after`, in `(granted_at, id)` order, and one row more when there is one.
async fn candidates(
    tx: &mut TenantTx,
    workspace: Uuid,
    direction: Direction,
    parties: &[Uuid],
    kind: Option<Kind>,
    after: Option<&After>,
) -> Result<Vec<Candidate>, StoreError> {
    let sql = match direction {
        Direction::WithMe => {
            "SELECT id, object_type, object_id, verb, kind, grantee_id, granted_by, \
             to_char(granted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
             (extract(epoch FROM expires_at) * 1000000)::bigint FROM grants \
             WHERE workspace_id = $1 AND grantee_id = ANY($2) AND ($3::text IS NULL OR object_type = $3) \
             AND ($4::timestamptz IS NULL OR (granted_at, id) > ($4::timestamptz, $5::uuid)) \
             ORDER BY granted_at, id LIMIT $6"
        }
        Direction::ByMe => {
            "SELECT id, object_type, object_id, verb, kind, grantee_id, granted_by, \
             to_char(granted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), \
             (extract(epoch FROM expires_at) * 1000000)::bigint FROM grants \
             WHERE workspace_id = $1 AND granted_by = ANY($2) AND ($3::text IS NULL OR object_type = $3) \
             AND ($4::timestamptz IS NULL OR (granted_at, id) > ($4::timestamptz, $5::uuid)) \
             ORDER BY granted_at, id LIMIT $6"
        }
    };
    Ok(sqlx::query_as(sql)
        .bind(workspace)
        .bind(parties)
        .bind(kind.map(Kind::word))
        .bind(after.map(|a| a.0.as_str()))
        .bind(after.map(|a| a.1))
        .bind(ROUND + 1)
        .fetch_all(&mut **tx)
        .await?)
}

/// Mounts [`grants::SHARED`] on `router`, answered from `routes`.
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_shared<S>(
    router: ApiRouter<S>,
    routes: &GrantRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let routes = routes.clone();
    router.mount(
        &grants::SHARED,
        move |caller: Option<Extension<Caller>>,
              Path(ws): Path<String>,
              RawQuery(raw): RawQuery,
              ApiQuery(query): ApiQuery<SharedQuery>| async move {
            let caller = signed_in(caller)?;
            routes
                .shared(caller, &ws, raw.as_deref(), query)
                .await
                .map_err(HttpError)
        },
    )
}
