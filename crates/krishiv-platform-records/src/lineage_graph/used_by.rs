// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What uses a table or a volume, by the stored definitions and not by what ran.
//!
//! Only views so far, from the edges their analysis stored. The answer says what it does not cover, because an empty
//! one does not mean that nothing uses the object.

use krishiv_platform_api::page::{decode, encode, filters_of};
use krishiv_platform_types::{PageSize, PageToken};
use serde_json::json;

use super::{
    Answer, ApiError, Audit, BTreeMap, Caller, Deserialize, Doc, Graph, Lineage, Method, NODE,
    NodeRef, ObjectKind, RouteEntry, Serialize, Stored, Uuid, WORKSPACE_USE, Walking, bad_field,
    database_error, incomplete_views, node_ref, schema, store_error, time_text,
};

/// How many incomplete definitions an answer names; the rest are only counted.
const MAX_INCOMPLETE: usize = 100;
/// What every answer says.
const UNSEEN_USES: &str = "There may be uses you cannot see.";
/// What the answer knows nothing of.
const NOT_RECORDED: [&str; 6] = [
    "saved queries",
    "dashboards",
    "jobs",
    "single queries",
    "Python tasks",
    "outside clients",
];

/// A definition that uses the node.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageUse {
    /// What uses it: `view` or `materialized_view`.
    pub kind: String,
    /// The id of what uses it.
    #[schema(value_type = String)]
    pub id: Uuid,
    /// Its full name.
    pub name: String,
    /// The part of the definition that uses it; absent when the definition has no parts.
    pub part: Option<String>,
    /// `read` or `write`.
    pub access: String,
    /// When the definition was last analysed.
    pub analysed_at: Option<String>,
}

/// A definition whose uses are not all known.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageIncompleteDefinition {
    /// `view` or `materialized_view`.
    pub kind: String,
    /// Its id.
    #[schema(value_type = String)]
    pub id: Uuid,
    /// Its full name.
    pub name: String,
}

/// What an answer about uses does not cover.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageUsedByCoverage {
    /// The kinds of use that are never recorded.
    pub not_recorded: Vec<String>,
    /// Definitions the caller may read that were not analysed, or not completely; the first 100.
    pub incomplete: Vec<LineageIncompleteDefinition>,
    /// How many such definitions there are, of those the caller may read.
    pub incomplete_total: usize,
}

/// What uses a node.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LineageUsedByAnswer {
    /// The uses the caller may see, by kind, name and id.
    pub items: Vec<LineageUse>,
    /// The next page; absent on the last.
    pub next_page_token: Option<PageToken>,
    /// Always there: the answer leaves out what the caller may not see, and does not count it.
    pub notice: String,
    /// What the answer does not cover.
    pub coverage: LineageUsedByCoverage,
}

/// The query of [`LINEAGE_USED_BY`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsedByQuery {
    node: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

#[derive(sqlx::FromRow)]
struct UseRow {
    view_id: Uuid,
    /// Microseconds.
    analysed_at: Option<i64>,
}

/// Whether a key is written as lineage stores it. Edges are found by their text, so another spelling of the same id
/// would find none and read as "nothing uses it".
fn is_stored_form(key: &str) -> bool {
    let (main, branch) = key
        .split_once('@')
        .map_or((key, None), |(main, branch)| (main, Some(branch)));
    let is_uuid = |text: &str| text.parse::<Uuid>().is_ok_and(|id| id.to_string() == text);
    // A path inside a volume is kept as its SHA-256 digest.
    let is_digest = |text: &str| {
        text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let object = match main.split_once(':') {
        Some(("table", id)) => is_uuid(id),
        Some(("volume", rest)) => match rest.split_once(':') {
            Some((id, path)) => is_uuid(id) && is_digest(path),
            None => is_uuid(rest),
        },
        _ => false,
    };
    object && branch.is_none_or(is_uuid)
}

fn view_ref(id: Uuid) -> NodeRef {
    NodeRef {
        key: format!("table:{id}"),
        kind: ObjectKind::Table,
        id,
    }
}

/// The order of the items, and the place a page token holds.
type Place = (String, String, Uuid);

fn place_in(token: &PageToken, filters: &str, now: jiff::Timestamp) -> Result<Place, ApiError> {
    let bad = || bad_field("page_token", "is not valid");
    let values = decode(token, filters, now)?;
    let [kind, name, id] = values.as_slice() else {
        return Err(bad());
    };
    let text = |value: &serde_json::Value| value.as_str().map(str::to_owned).ok_or_else(bad);
    Ok((
        text(kind)?,
        text(name)?,
        text(id)?.parse().map_err(|_| bad())?,
    ))
}

impl Lineage {
    pub(super) async fn used_by(
        &self,
        caller: Caller,
        workspace: Uuid,
        query: UsedByQuery,
        raw: Option<&str>,
    ) -> Result<LineageUsedByAnswer, ApiError> {
        let node = query.node.ok_or_else(|| bad_field("node", "is required"))?;
        let size = usize::try_from(PageSize::new(query.page_size)?.get()).unwrap_or(usize::MAX);
        let filters = filters_of(raw);
        let now = jiff::Timestamp::now();
        let after = query
            .page_token
            .as_ref()
            .map(|token| place_in(token, &filters, now))
            .transpose()?;

        self.check_start(caller, workspace, &node).await?;
        let (rows, incomplete) = self.stored_uses(caller, workspace, &node).await?;

        let refs: Vec<NodeRef> = rows.iter().map(|row| view_ref(row.view_id)).collect();
        let mut seen = self.seen_views(caller, workspace, &refs).await?;
        let mut uses: Vec<(Place, Option<i64>)> = rows
            .into_iter()
            .filter_map(|row| {
                let (kind, name) = seen.remove(&row.view_id)?;
                Some(((kind, name, row.view_id), row.analysed_at))
            })
            .filter(|(place, _)| after.as_ref().is_none_or(|after| place > after))
            .collect();
        uses.sort();
        let more = uses.len() > size;
        uses.truncate(size);
        let next_page_token = uses.last().filter(|_| more).map(|((kind, name, id), _)| {
            encode(vec![json!(kind), json!(name), json!(id)], &filters, now)
        });
        let items = uses
            .into_iter()
            .map(|((kind, name, id), analysed_at)| {
                Ok(LineageUse {
                    kind,
                    id,
                    name,
                    part: None,
                    access: "read".to_owned(),
                    analysed_at: analysed_at.map(time_text).transpose()?,
                })
            })
            .collect::<Result<_, ApiError>>()?;

        Ok(LineageUsedByAnswer {
            items,
            next_page_token,
            notice: UNSEEN_USES.to_owned(),
            coverage: self
                .used_by_coverage(caller, workspace, &incomplete)
                .await?,
        })
    }

    /// Refuses a node the caller may not see, as it refuses one that does not exist.
    async fn check_start(
        &self,
        caller: Caller,
        workspace: Uuid,
        node: &str,
    ) -> Result<(), ApiError> {
        if !is_stored_form(node) {
            return Err(
                ApiError::not_found().with_cause("the key is not in the form that lineage stores")
            );
        }
        let mut stored = Stored {
            store: &self.store,
            sight: self.sight.as_ref(),
            caller,
            workspace,
            walking: Walking::Impact,
            seen: BTreeMap::new(),
            names: BTreeMap::new(),
        };
        if !stored.visible(&[node.to_owned()]).await?.contains(node) {
            return Err(ApiError::not_found().with_cause("no visible node has the key asked for"));
        }
        // An admin is told of a dropped object, but only of one that lineage names.
        if stored.seen.get(node).is_some_and(|seen| seen.dropped)
            && !stored
                .name_dropped(&[node.to_owned()])
                .await?
                .contains(node)
        {
            return Err(ApiError::not_found().with_cause("lineage does not name the dropped node"));
        }
        Ok(())
    }

    /// The live views that read `node`, and the views whose edges cannot be trusted.
    async fn stored_uses(
        &self,
        caller: Caller,
        workspace: Uuid,
        node: &str,
    ) -> Result<(Vec<UseRow>, Vec<Uuid>), ApiError> {
        // A path inside a volume is a node of its own, and reading it uses the volume.
        let whole_volume = node_ref(node)
            .filter(|found| {
                found.kind == ObjectKind::Volume && node == format!("volume:{}", found.id)
            })
            .map(|found| found.id);
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(store_error)?;
        let rows = sqlx::query_as::<_, UseRow>(
            "SELECT o.id AS view_id, (extract(epoch FROM v.analysed_at) * 1000000)::bigint AS analysed_at \
             FROM objects o \
             LEFT JOIN lineage_views v \
                    ON v.org_id = o.org_id AND v.workspace_id = o.workspace_id AND v.view_id = o.id \
             WHERE o.org_id = $1 AND o.workspace_id = $2 AND o.state = 'live' AND o.deleted_at IS NULL \
               AND o.id IN (SELECT e.view_id FROM lineage_view_edges e \
                            WHERE e.org_id = $1 AND e.workspace_id = $2 \
                              AND (e.source_node = $3 OR (e.source_kind = 'volume' AND e.source_id = $4)))",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(node)
        .bind(whole_volume)
        .fetch_all(&mut *tx)
        .await
        .map_err(database_error)?;
        let incomplete = incomplete_views(&mut tx, caller.org_id, workspace).await?;
        Ok((rows, incomplete))
    }

    /// The kind and name of each view the caller may see.
    async fn seen_views(
        &self,
        caller: Caller,
        workspace: Uuid,
        views: &[NodeRef],
    ) -> Result<BTreeMap<Uuid, (String, String)>, ApiError> {
        if views.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut seen = self.sight.nodes(caller, workspace, views).await?;
        Ok(views
            .iter()
            .filter_map(|view| {
                let seen = seen.remove(&view.key).filter(|seen| !seen.dropped)?;
                Some((view.id, (seen.kind, seen.name?)))
            })
            .collect())
    }

    async fn used_by_coverage(
        &self,
        caller: Caller,
        workspace: Uuid,
        incomplete: &[Uuid],
    ) -> Result<LineageUsedByCoverage, ApiError> {
        // That a definition is incomplete says something about its text, so only its readers are told.
        let readable: Vec<NodeRef> = if incomplete.is_empty() {
            Vec::new()
        } else {
            self.sight
                .definitions(caller, workspace, incomplete)
                .await?
                .into_iter()
                .map(view_ref)
                .collect()
        };
        let mut incomplete: Vec<LineageIncompleteDefinition> = self
            .seen_views(caller, workspace, &readable)
            .await?
            .into_iter()
            .map(|(id, (kind, name))| LineageIncompleteDefinition { kind, id, name })
            .collect();
        incomplete.sort_by(|a, b| (&a.kind, &a.name, a.id).cmp(&(&b.kind, &b.name, b.id)));
        let incomplete_total = incomplete.len();
        incomplete.truncate(MAX_INCOMPLETE);
        Ok(LineageUsedByCoverage {
            not_recorded: NOT_RECORDED.map(str::to_owned).to_vec(),
            incomplete,
            incomplete_total,
        })
    }
}

/// `GET /api/v1/w/{ws}/lineage/used-by`.
pub static LINEAGE_USED_BY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/lineage/used-by",
    WORKSPACE_USE,
    Audit::ReadNotRecorded,
)
.phase(1)
.lists(&["kind", "name", "id"])
.text_query(&[NODE])
.doc(Doc {
    operation_id: "get_lineage_used_by",
    summary: "The definitions that use a node, as far as the caller may see them.",
    request: None,
    answers: &[Answer::json(
        200,
        "One page of uses, and what the answer does not cover.",
        schema::<LineageUsedByAnswer>,
    )],
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_key_as_lineage_stores_it_is_looked_up() {
        let id = "0190a5f0-1b2c-7d3e-8f40-abcdefabcdef";
        let upper = id.to_uppercase();
        let digest = "ab12".repeat(16);
        for key in [
            format!("table:{id}"),
            format!("table:{id}@{id}"),
            format!("volume:{id}"),
            format!("volume:{id}:{digest}"),
            format!("volume:{id}:{digest}@{id}"),
        ] {
            assert!(is_stored_form(&key), "{key}");
        }
        for key in [
            format!("table:{upper}"),
            format!("table:{}", id.replace('-', "")),
            format!("table:{id}:x"),
            format!("table:{id}@"),
            format!("table:{id}@{upper}"),
            format!("volume:{upper}"),
            format!("volume:{id}:"),
            format!("volume:{id}:ab12"),
            format!("volume:{id}:{}", digest.to_uppercase()),
            format!("path:{id}"),
            id.to_owned(),
            String::new(),
        ] {
            assert!(!is_stored_form(&key), "{key}");
        }
    }
}
