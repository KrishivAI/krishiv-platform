// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table's statistics: `GET /tables/{id}/stats`, the trend of its commits, and `PUT` and `DELETE` of
//! `/tables/{id}/stats/mute` (the access rules are in [`super::super::routes`]).
//!
//! The trend takes `READ` on the table, as its commits do: the counts are a property of its data. A table the caller
//! cannot see is `404`, and one that a row filter or a column mask applies to for the caller is `403`: the counts are
//! of the rows it keeps from the caller.
//!
//! A mute is the state of a retired table, which the freshness and volume rules (`crate::quality`) leave alone; the
//! mute closes its open events. It is changed by the table's owner and by whoever has `MANAGE` on it, in one transaction
//! with its record. Doing it twice changes nothing: the first `muted_at` stays, and an unmute of a table that is not
//! muted answers as one that was.

use axum::response::Response;
use krishiv_platform_api::audited::Changed;
use krishiv_platform_api::{Caller, page, time_text};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_types::ApiError;
use uuid::Uuid;

use super::super::trash_gate::Need;
use super::super::wire::{MuteAnswer, SecurableKind, StatsItem, TableStats};
use super::writes::{Write, stored};
use super::{BrowseRoutes, Level, PageQuery, Stop, bad_token, limit, seen, size_of};
use crate::quality;

/// A `table_commit_stats` row as the trend reads it, its time in microseconds.
#[derive(sqlx::FromRow)]
struct StatsRow {
    seq: i64,
    at: i64,
    snapshot_id: i64,
    moved: Option<String>,
    operation: Option<String>,
    total_records: Option<i64>,
    added_records: Option<i64>,
    deleted_records: Option<i64>,
    total_position_deletes: Option<i64>,
    total_equality_deletes: Option<i64>,
    total_bytes: Option<i64>,
    total_data_files: Option<i64>,
    total_delete_files: Option<i64>,
    inconsistent: bool,
}

impl StatsRow {
    fn item(self) -> Result<StatsItem, ApiError> {
        Ok(StatsItem {
            id: self.seq,
            committed_at: time_text(self.at)?,
            snapshot_id: self.snapshot_id.to_string(),
            moved: self.moved,
            operation: self.operation,
            total_records: self.total_records,
            added_records: self.added_records,
            deleted_records: self.deleted_records,
            total_position_deletes: self.total_position_deletes,
            total_equality_deletes: self.total_equality_deletes,
            total_bytes: self.total_bytes,
            total_data_files: self.total_data_files,
            total_delete_files: self.total_delete_files,
            inconsistent: self.inconsistent,
        })
    }
}

impl BrowseRoutes {
    /// `GET /tables/{id}/stats`: the commits that moved the head of `main`, newest first.
    pub(super) async fn stats(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
        raw: Option<&str>,
        query: PageQuery,
    ) -> Result<TableStats, Stop> {
        let now = self.clock.now();
        let size = size_of(query.page_size)?;
        let filters = page::filters_of(raw);
        let before = query
            .page_token
            .map(|token| {
                let key = page::decode(&token, &filters, now)?;
                match key.as_slice() {
                    [seq] => seq.as_i64(),
                    _ => None,
                }
                .ok_or_else(bad_token)
            })
            .transpose()?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if !row.may(rights.as_ref(), Need::Read)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                "You may not read this table, so not its statistics either.",
            ));
        }
        let policies = row
            .policed(self.gate.as_ref(), &mut tx, caller, workspace)
            .await?;
        if !policies.is_empty() {
            return Err(Stop::policed(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                policies,
            ));
        }
        let mut rows: Vec<StatsRow> = sqlx::query_as(
            "SELECT seq, (extract(epoch FROM at) * 1000000)::bigint AS at, snapshot_id, moved, operation, \
             total_records, added_records, deleted_records, total_position_deletes, total_equality_deletes, \
             total_bytes, total_data_files, total_delete_files, inconsistent FROM table_commit_stats \
             WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 AND ($4::bigint IS NULL OR seq < $4) \
             ORDER BY seq DESC LIMIT $5",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(id)
        .bind(before)
        .bind(limit(size))
        .fetch_all(&mut *tx)
        .await?;
        let muted_at = muted_at(&mut tx, caller, workspace, id).await?;
        tx.commit().await?;

        let more = rows.len() > size;
        rows.truncate(size);
        let next_page_token = rows
            .last()
            .filter(|_| more)
            .map(|row| page::encode(vec![row.seq.into()], &filters, now));
        let items = rows
            .into_iter()
            .map(StatsRow::item)
            .collect::<Result<Vec<_>, ApiError>>()?;
        Ok(TableStats {
            muted_at: muted_at.map(time_text).transpose()?,
            items,
            next_page_token,
        })
    }

    /// `PUT` (`mute`) and `DELETE` of `/tables/{id}/stats/mute`.
    pub(super) async fn mute(&self, write: &Write<'_>, mute: bool) -> Result<Response, Stop> {
        let (mut tx, rights) = self.locked(write).await?;
        let row = Self::held(&mut tx, &rights, Level::Object, write.id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if !row.may(rights.as_ref(), Need::Manage)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                write.action(),
                "MANAGE",
                "You may not mute or unmute this table.",
            ));
        }
        let org = write.caller.org_id;
        let at: Option<i64> = if mute {
            let at = sqlx::query_scalar(
                "INSERT INTO table_quality_state (org_id, workspace_id, table_id, muted_at, muted_by) \
                 VALUES ($1, $2, $3, now(), $4) \
                 ON CONFLICT (org_id, workspace_id, table_id) DO UPDATE SET \
                 muted_by = CASE WHEN table_quality_state.muted_at IS NULL THEN EXCLUDED.muted_by \
                                 ELSE table_quality_state.muted_by END, \
                 muted_at = COALESCE(table_quality_state.muted_at, EXCLUDED.muted_at) \
                 RETURNING (extract(epoch FROM muted_at) * 1000000)::bigint",
            )
            .bind(org)
            .bind(write.workspace)
            .bind(write.id)
            .bind(write.caller.principal_id)
            .fetch_one(&mut *tx)
            .await?;
            let key = quality::Key {
                org,
                workspace: write.workspace,
                table: write.id,
            };
            quality::quiet(&mut tx, key).await?;
            at
        } else {
            sqlx::query(
                "UPDATE table_quality_state SET muted_at = NULL, muted_by = NULL \
                 WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3",
            )
            .bind(org)
            .bind(write.workspace)
            .bind(write.id)
            .execute(&mut *tx)
            .await?;
            None
        };
        let id = write.id.to_string();
        let full_name = row.full_name();
        write
            .recorder
            .record(
                &mut tx,
                write.entry,
                &Changed {
                    table: RecordTable::Workspace,
                    object: Object {
                        kind: kind.word(),
                        id: Some(&id),
                        name: Some(&full_name),
                    },
                    changes: &[],
                    details: &[],
                    compute_id: None,
                },
            )
            .await
            .map_err(|e| e.0)?;
        let answer = MuteAnswer {
            id,
            muted_at: at.map(time_text).transpose()?,
        };
        stored(tx, write, axum::http::StatusCode::OK, &answer).await
    }
}

/// When the table was muted, in microseconds.
async fn muted_at(
    tx: &mut krishiv_platform_store::TenantTx,
    caller: &Caller,
    workspace: Uuid,
    id: Uuid,
) -> Result<Option<i64>, Stop> {
    let at: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM muted_at) * 1000000)::bigint FROM table_quality_state \
         WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(at.flatten())
}
