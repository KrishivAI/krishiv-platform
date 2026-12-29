// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Reads of shares: one, the lists, and the rows.

use axum::http::header;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::{Caller, new_support_id, page, store_error};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::result_shares::{DEFAULT_SHARING, SHARING_KEY, sharing_enabled};
use krishiv_platform_types::{ApiError, FieldProblem, PageToken, PlatformId, ResultShareId};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ResultShares;
use super::create::sql;
use super::files::ShareFolder;
use super::people::is_admin;
use super::route::READ_ROWS;
use super::view::{Row, select_share};
use super::wire::{ResultShare, ResultSharePage};
use crate::api::refusal::Refusal;
use crate::iceberg::trace::party;
use crate::volumes::upload_route::storage_refusal;

/// The class of a read of a share that is over.
const ENDED_CLASS: &str = "KRISHIV_RESULT_SHARE_ENDED";

/// The answer for a share that is over; it does not say why.
pub(super) fn ended() -> ApiError {
    ApiError::gone("This share has ended.").with_class(ENDED_CLASS, None)
}

/// Which shares a list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Direction {
    /// The ones the caller can read now.
    WithMe,
    /// The caller's own, ended ones too.
    ByMe,
    /// Every one of the workspace.
    All,
}

/// Where a read of rows stands.
enum Gate {
    /// The caller is not one of the share's people, or there is no such share.
    Hidden,
    /// It is over, or not ready.
    Over,
    /// The rows may be read: how many pages there are, and the volume's id and location.
    Open(i32, Uuid, String),
}

impl ResultShares {
    /// One share. Someone it is not for learns nothing of it, unless they administer the workspace.
    pub(super) async fn get(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        share: Uuid,
    ) -> Result<ResultShare, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let row = one(&mut tx, (caller.org_id, workspace_id), share).await?;
        let admin = is_admin(&mut tx, workspace_id, caller.principal_id)
            .await
            .map_err(sql)?;
        let row = row
            .filter(|row| admin || row.names(caller.principal_id))
            .ok_or_else(ApiError::not_found)?;
        row.shown(&mut tx, caller.principal_id, admin, self.clock.now())
            .await
    }

    /// One page of a list, newest first.
    pub(super) async fn list(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        direction: Direction,
        (size, token, filters): (u32, Option<&PageToken>, &str),
    ) -> Result<ResultSharePage, ApiError> {
        let now = self.clock.now();
        let after = token
            .map(|token| page::decode(token, filters, now))
            .transpose()?
            .map(|values| after_of(&values).ok_or_else(page::no_longer_valid))
            .transpose()?;
        let principal = caller.principal_id;
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let admin = is_admin(&mut tx, workspace_id, principal)
            .await
            .map_err(sql)?;
        if direction == Direction::All && !admin {
            return Err(ApiError::permission_denied(
                "Only an admin of the workspace can list all its shared results.",
                serde_json::json!([]),
            ));
        }
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let mut rows: Vec<Row> = sqlx::query_as(select_share!(
            "AND CASE $3 \
               WHEN 'with_me' THEN r.state = 'ready' AND r.ends_at > to_timestamp($5::bigint / 1000000.0) \
                 AND EXISTS (SELECT 1 FROM result_share_people p WHERE p.org_id = r.org_id \
                   AND p.workspace_id = r.workspace_id AND p.share_id = r.id AND p.principal = $4) \
               WHEN 'by_me' THEN r.sharer = $4 \
               ELSE true END \
             AND ($6::bigint IS NULL \
               OR (r.created_at, r.id) < (to_timestamp($6::bigint / 1000000.0), $7::uuid)) \
             ORDER BY r.created_at DESC, r.id DESC LIMIT $8"
        ))
        .bind(caller.org_id)
        .bind(workspace_id)
        .bind(match direction {
            Direction::WithMe => "with_me",
            Direction::ByMe => "by_me",
            Direction::All => "all",
        })
        .bind(principal)
        .bind(now.as_microsecond())
        .bind(after.map(|(created, _)| created))
        .bind(after.map(|(_, id)| id))
        .bind(i64::try_from(size).unwrap_or(i64::MAX).saturating_add(1))
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
        let more = rows.len() > size;
        rows.truncate(size);
        let next_page_token = rows.last().filter(|_| more).map(|last| {
            page::encode(
                vec![last.created_at.into(), last.id.to_string().into()],
                filters,
                now,
            )
        });
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(row.shown(&mut tx, principal, admin, now).await?);
        }
        Ok(ResultSharePage {
            items,
            next_page_token,
            sharing_enabled: sharing_enabled(&mut tx).await.map_err(sql)?,
        })
    }

    /// One page of rows. The checks run before the storage is read and again with the read's audit record, so
    /// nothing is sent of a share that ended meanwhile and no read is sent without its record.
    pub(super) async fn rows(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        share: Uuid,
        page: u32,
        recorder: &Recorder,
    ) -> Result<Response, ApiError> {
        let ids = (caller.org_id, workspace_id);
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        let first = gate(&mut tx, ids, share, caller.principal_id).await?;
        drop(tx);
        let (pages, volume_id, location) = match first {
            Gate::Open(pages, volume_id, location) => (pages, volume_id, location),
            Gate::Over => return Err(ended()),
            Gate::Hidden => return Err(self.hidden(caller, workspace_id, share, recorder).await),
        };
        let pages = u32::try_from(pages).unwrap_or(0);
        if page == 0 || page > pages {
            return Err(ApiError::invalid_fields(
                "The page is not valid.",
                vec![FieldProblem {
                    field: "page".to_owned(),
                    problem: format!("must be between 1 and {pages}"),
                }],
            ));
        }
        let folder = ShareFolder {
            org_id: caller.org_id,
            workspace_id,
            volume_id,
            location,
            share_id: share,
            principal: caller.principal_id,
            support_id: new_support_id().to_string(),
        };
        let stored = self.files.read(&folder, page).await;

        let mut tx = self
            .store
            .workspace(caller.org_id, workspace_id)
            .await
            .map_err(store_error)?;
        match gate(&mut tx, ids, share, caller.principal_id).await? {
            Gate::Open(..) => {}
            Gate::Over => return Err(ended()),
            Gate::Hidden => {
                drop(tx);
                return Err(self.hidden(caller, workspace_id, share, recorder).await);
            }
        }
        let next = (page < pages).then(|| page.saturating_add(1));
        let body = with_next(stored.map_err(|e| storage_refusal(&e))?, next)?;
        let id = ResultShareId::from_uuid(share).to_string();
        let number = page.to_string();
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: ResultShareId::KIND.name,
                id: Some(&id),
                name: None,
            },
            changes: &[],
            details: &[("page", &number)],
            compute_id: None,
        };
        recorder
            .record(&mut tx, &READ_ROWS, &on)
            .await
            .map_err(|e| e.0)?;
        tx.commit().await.map_err(store_error)?;
        Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            body,
        )
            .into_response())
    }

    /// The refusal of rows to someone the share is not for, with its `denied` record. It reads as a share that is
    /// not there.
    async fn hidden(
        &self,
        caller: Caller,
        workspace_id: Uuid,
        share: Uuid,
        recorder: &Recorder,
    ) -> ApiError {
        let recorded = async {
            let mut tx = self.store.workspace(caller.org_id, workspace_id).await?;
            let (kind, id) = party(&mut tx, caller.principal_id).await?;
            drop(tx);
            Refusal {
                org: caller.org_id,
                workspace: workspace_id,
                action: "result_share.read",
                privilege: None,
                policies: &[],
                party: &(id, kind),
                kind: ResultShareId::KIND.name,
                id: &ResultShareId::from_uuid(share).to_string(),
                recorder,
            }
            .record(&self.store, self.clock.now())
            .await
        };
        match recorded.await {
            Ok(()) => ApiError::not_found(),
            Err(error) => store_error(error),
        }
    }
}

/// The share of the workspace, if it is there.
async fn one(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    share: Uuid,
) -> Result<Option<Row>, ApiError> {
    sqlx::query_as(select_share!("AND r.id = $3"))
        .bind(org_id)
        .bind(workspace_id)
        .bind(share)
        .fetch_optional(conn)
        .await
        .map_err(sql)
}

/// What the gate reads: listed or sharer, open now, pages, and the volume's id and location.
type GateRow = (bool, bool, i32, Option<Uuid>, Option<String>);

/// Whether `principal` may read the share's rows now, in one query and by the database's clock.
async fn gate(
    conn: &mut PgConnection,
    (org_id, workspace_id): (Uuid, Uuid),
    share: Uuid,
    principal: Uuid,
) -> Result<Gate, ApiError> {
    let found: Option<GateRow> = sqlx::query_as(
        "WITH active AS ( \
           SELECT p.id FROM principals p WHERE p.kind = 'person' AND p.state = 'active' \
             AND EXISTS (SELECT 1 FROM workspace_memberships_of($2, p.id)) \
             AND (p.id = $4 OR p.id = (SELECT sharer FROM result_shares \
               WHERE org_id = $1 AND workspace_id = $2 AND id = $3))) \
         SELECT \
           (r.sharer = $4 OR EXISTS (SELECT 1 FROM result_share_people l WHERE l.org_id = r.org_id \
              AND l.workspace_id = r.workspace_id AND l.share_id = r.id AND l.principal = $4)) \
             AND $4 IN (SELECT id FROM active), \
           r.state = 'ready' AND now() < r.ends_at AND r.sharer IN (SELECT id FROM active) \
             AND EXISTS (SELECT 1 FROM workspaces w \
               WHERE w.org_id = r.org_id AND w.id = r.workspace_id AND w.state = 'active') \
             AND COALESCE((SELECT (value::jsonb #>> '{}')::boolean FROM workspace_settings \
               WHERE workspace_id = r.workspace_id AND key = $5), $6), \
           r.pages, v.object_id, v.location \
         FROM result_shares r \
         LEFT JOIN (volumes v \
           JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
             AND o.name = $7 AND o.kind = 'volume' AND o.deleted_at IS NULL \
           JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
             AND s.name = $8 \
           JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
             AND c.kind = 'system' AND c.deleted_at IS NULL) \
           ON v.org_id = r.org_id AND v.workspace_id = r.workspace_id \
         WHERE r.org_id = $1 AND r.workspace_id = $2 AND r.id = $3",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(share)
    .bind(principal)
    .bind(SHARING_KEY)
    .bind(DEFAULT_SHARING)
    .bind(super::create::VOLUME)
    .bind(crate::volumes::hidden::WORKSPACE_SCHEMA)
    .fetch_optional(conn)
    .await
    .map_err(sql)?;
    Ok(match found {
        None | Some((false, ..)) => Gate::Hidden,
        Some((true, true, pages, Some(volume_id), Some(location))) => {
            Gate::Open(pages, volume_id, location)
        }
        Some(_) => Gate::Over,
    })
}

/// The stored page with the number of the next one. The page is a JSON object without that field, and its bytes are
/// sent as they were stored: values are not read and written again.
fn with_next(stored: Vec<u8>, next: Option<u32>) -> Result<Vec<u8>, ApiError> {
    let Some(next) = next else {
        return Ok(stored);
    };
    let rest = stored
        .strip_prefix(b"{")
        .filter(|rest| rest.len() > 1)
        .ok_or_else(|| {
            crate::table_loads::table::internal(krishiv_platform_types::log::Cause::new(
                "a share's page is not a JSON object",
            ))
        })?;
    let mut body = format!("{{\"next_page_token\":\"{next}\",").into_bytes();
    body.extend_from_slice(rest);
    Ok(body)
}

/// The place a page token names: the last share's time and id.
fn after_of(values: &[serde_json::Value]) -> Option<(i64, Uuid)> {
    let [created, id] = values else { return None };
    Some((created.as_i64()?, id.as_str()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn a_stored_page_gains_only_the_next_pages_number() {
        let stored = br#"{"columns":[],"rows":[["1.10"]]}"#.to_vec();
        assert_eq!(with_next(stored.clone(), None).unwrap(), stored);
        let sent = with_next(stored, Some(3)).unwrap();
        assert_eq!(
            sent,
            br#"{"next_page_token":"3","columns":[],"rows":[["1.10"]]}"#
        );
        assert!(with_next(b"[1]".to_vec(), Some(2)).is_err());
        assert!(with_next(b"{}".to_vec(), Some(2)).is_err());
    }

    #[test]
    fn a_page_token_of_another_shape_names_no_place() {
        let id = Uuid::now_v7();
        assert_eq!(after_of(&[7.into(), id.to_string().into()]), Some((7, id)));
        assert_eq!(after_of(&[7.into()]), None);
        assert_eq!(after_of(&["7".into(), id.to_string().into()]), None);
    }
}
