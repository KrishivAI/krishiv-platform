// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /alert-events`: what the workspace's alert rules and the table rules (`crate::quality`) found, newest first.
//!
//! **Every member gets the list; each event's subject is checked as the caller.** An event whose subject the caller may
//! not see stays in the list with its kind and times, without `subject_id` and `figures` and with `subject_hidden`: an
//! alert that silently is not there would be worse. Where the rule and the subject are one object (a table, a chart
//! alert) the rule's id and name are left out too, and `?rule=` with such an id answers an empty list, so it does not
//! confirm the object.
//!
//! - A **table** is there for whoever sees it; its figures are properties of its data and need `READ`, as its
//!   statistics do. They count every row, so whoever a row filter or a column mask applies to does not get them.
//! - The **workspace** is there for every member, a refused **principal** for itself and the admins.
//! - An **alert** (`alert`, `alert_run_as`) is there for whoever may read it: its creator, and who has the right to
//!   read the workspace's alerts.
//! - Any other subject is hidden from everyone until the rules that write it bring their check here.
//!
//! A page's tables are read in one statement, not one for each event; the filters and masks once for each table.

use std::collections::{HashMap, HashSet};

use krishiv_platform_api::{Caller, page, time_text};
use krishiv_platform_types::{AlertId, ApiError, Page, PageToken, PlatformId, WorkspaceId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::super::trash_gate::Need;
use super::super::wire::AlertEventItem;
use super::{BrowseRoutes, OBJECTS_BY_IDS, Row, Stop, bad_token, limit, refused, size_of};

/// `?rule=&state=&page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventsQuery {
    rule: Option<String>,
    state: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// An `alert_events` row, its times in microseconds.
#[derive(sqlx::FromRow)]
struct EventRow {
    id: i64,
    rule_id: String,
    rule_name: String,
    kind: String,
    fired_at: i64,
    resolved_at: Option<i64>,
    subject_kind: String,
    subject_id: String,
    figures: Value,
}

/// What the caller may know of an event's subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sight {
    Hidden,
    /// Its id, not the numbers.
    Named,
    Full,
}

/// Whether an event's subject is an alert, whose id is the event's rule id too.
fn is_alert(subject_kind: &str) -> bool {
    matches!(subject_kind, "alert" | "alert_run_as")
}

impl EventRow {
    /// The rule and the subject are one object, so the rule's id and name are the subject's.
    fn is_its_own_rule(&self) -> bool {
        self.subject_kind == "table" || is_alert(&self.subject_kind)
    }

    fn item(self, sight: Sight) -> Result<AlertEventItem, ApiError> {
        let shown = sight != Sight::Hidden;
        let rule = shown || !self.is_its_own_rule();
        Ok(AlertEventItem {
            id: self.id,
            rule_id: rule.then_some(self.rule_id),
            rule_name: rule.then_some(self.rule_name),
            kind: self.kind,
            fired_at: time_text(self.fired_at)?,
            resolved_at: self.resolved_at.map(time_text).transpose()?,
            subject_kind: self.subject_kind,
            subject_id: shown.then_some(self.subject_id),
            subject_hidden: !shown,
            figures: (sight == Sight::Full).then_some(self.figures),
        })
    }
}

/// `?state=` as "is open".
fn open_of(state: Option<&str>) -> Result<Option<bool>, ApiError> {
    match state {
        None => Ok(None),
        Some("open") => Ok(Some(true)),
        Some("resolved") => Ok(Some(false)),
        Some(_) => Err(refused("state", "is not one of open, resolved")),
    }
}

impl BrowseRoutes {
    /// Whether the caller may read every alert of the workspace.
    async fn reads_alerts(&self, caller: &Caller, workspace: Uuid) -> Result<bool, ApiError> {
        let Some(holds) = &self.holds else {
            return Ok(false);
        };
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        holds.holds(caller, "read", "alert", &params).await
    }

    /// `GET /alert-events`: the events, newest first.
    pub(super) async fn events(
        &self,
        caller: &Caller,
        workspace: Uuid,
        raw: Option<&str>,
        query: EventsQuery,
    ) -> Result<Page<AlertEventItem>, Stop> {
        let now = self.clock.now();
        let size = size_of(query.page_size)?;
        let open = open_of(query.state.as_deref())?;
        if query.rule.as_deref().is_some_and(|r| r.contains('\0')) {
            return Err(refused("rule", "is not valid").into());
        }
        let filters = page::filters_of(raw);
        let before = query
            .page_token
            .map(|token| {
                let key = page::decode(&token, &filters, now)?;
                match key.as_slice() {
                    [at, id] => at.as_i64().zip(id.as_i64()),
                    _ => None,
                }
                .ok_or_else(bad_token)
            })
            .transpose()?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let mut rows: Vec<EventRow> = sqlx::query_as(
            "SELECT id, rule_id, rule_name, kind, (extract(epoch FROM fired_at) * 1000000)::bigint AS fired_at, \
             (extract(epoch FROM resolved_at) * 1000000)::bigint AS resolved_at, subject_kind, subject_id, figures \
             FROM alert_events \
             WHERE org_id = $1 AND workspace_id = $2 AND ($3::text IS NULL OR rule_id = $3) \
             AND ($4::boolean IS NULL OR (resolved_at IS NULL) = $4) \
             AND ($5::bigint IS NULL \
                  OR (fired_at, id) < ('epoch'::timestamptz + $5 * interval '1 microsecond', $6::bigint)) \
             ORDER BY fired_at DESC, id DESC LIMIT $7",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(query.rule.as_deref())
        .bind(open)
        .bind(before.map(|(at, _)| at))
        .bind(before.map(|(_, id)| id))
        .bind(limit(size))
        .fetch_all(&mut *tx)
        .await?;

        let more = rows.len() > size;
        rows.truncate(size);
        let ids: Vec<Uuid> = rows
            .iter()
            .filter(|e| e.subject_kind == "table")
            .filter_map(|e| e.subject_id.parse().ok())
            .collect();
        let mut tables = HashMap::new();
        if !ids.is_empty() {
            let found: Vec<Row> = sqlx::query_as(OBJECTS_BY_IDS)
                .bind(&ids)
                .fetch_all(&mut *tx)
                .await?;
            for row in found {
                let sight = if !row.may(rights.as_ref(), Need::See)? {
                    Sight::Hidden
                } else if row.may(rights.as_ref(), Need::Read)?
                    && row
                        .policed(self.gate.as_ref(), &mut tx, caller, workspace)
                        .await?
                        .is_empty()
                {
                    Sight::Full
                } else {
                    Sight::Named
                };
                tables.insert(row.id.to_string(), sight);
            }
        }
        let mut alerts: HashSet<Uuid> = rows
            .iter()
            .filter(|e| is_alert(&e.subject_kind))
            .filter_map(|e| e.subject_id.parse::<AlertId>().ok())
            .map(|id| id.as_uuid())
            .collect();
        let named = alerts.len();
        if named > 0 {
            alerts = sqlx::query_scalar(
                "SELECT id FROM alerts WHERE org_id = $1 AND workspace_id = $2 AND id = ANY($3) AND created_by = $4 \
                   AND deleted_at IS NULL",
            )
            .bind(caller.org_id)
            .bind(workspace)
            .bind(alerts.into_iter().collect::<Vec<_>>())
            .bind(caller.principal_id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
        }
        tx.commit().await?;
        // Asked without a transaction: the question takes a connection of its own.
        let all_alerts = alerts.len() < named && self.reads_alerts(caller, workspace).await?;

        let me = caller.principal_id.to_string();
        let sight = |event: &EventRow| match event.subject_kind.as_str() {
            "table" => tables
                .get(&event.subject_id)
                .copied()
                .unwrap_or(Sight::Hidden),
            "workspace" => Sight::Full,
            "principal" if rights.admin() || event.subject_id == me => Sight::Full,
            kind if is_alert(kind) => {
                let own = event
                    .subject_id
                    .parse::<AlertId>()
                    .is_ok_and(|id| alerts.contains(&id.as_uuid()));
                if own || all_alerts {
                    Sight::Full
                } else {
                    Sight::Hidden
                }
            }
            _ => Sight::Hidden,
        };
        let mut next_page_token = rows
            .last()
            .filter(|_| more)
            .map(|row| page::encode(vec![row.fired_at.into(), row.id.into()], &filters, now));
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let sight = sight(&row);
            if query.rule.is_some() && sight == Sight::Hidden && row.is_its_own_rule() {
                // Every event of this rule has this subject: the caller named an object they may not see.
                next_page_token = None;
                continue;
            }
            items.push(row.item(sight)?);
        }
        Ok(Page {
            items,
            next_page_token,
        })
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn event(subject_kind: &str) -> EventRow {
        EventRow {
            id: 7,
            rule_id: "r".to_owned(),
            rule_name: "Late".to_owned(),
            kind: "k".to_owned(),
            fired_at: 0,
            resolved_at: None,
            subject_kind: subject_kind.to_owned(),
            subject_id: "s".to_owned(),
            figures: serde_json::json!({ "rows_after": 1 }),
        }
    }

    #[test]
    fn a_hidden_subject_leaves_the_kind_and_the_times() {
        let item = event("table").item(Sight::Hidden).unwrap();
        assert!(item.subject_hidden);
        assert_eq!(
            (item.kind.as_str(), item.subject_kind.as_str()),
            ("k", "table")
        );
        assert_eq!(item.fired_at, "1970-01-01T00:00:00Z");
        assert_eq!((item.rule_id, item.rule_name), (None, None));
        assert_eq!((item.subject_id, item.figures), (None, None));

        // A rule of its own is not the subject.
        let item = event("compute").item(Sight::Hidden).unwrap();
        assert_eq!(item.rule_id.as_deref(), Some("r"));
        assert_eq!((item.subject_id, item.figures), (None, None));
    }

    #[test]
    fn a_named_subject_has_no_figures() {
        let item = event("table").item(Sight::Named).unwrap();
        assert!(!item.subject_hidden);
        assert_eq!(item.subject_id.as_deref(), Some("s"));
        assert_eq!(item.figures, None);
        assert!(event("table").item(Sight::Full).unwrap().figures.is_some());
    }

    #[test]
    fn an_unknown_state_is_refused() {
        assert_eq!(open_of(None).unwrap(), None);
        assert_eq!(open_of(Some("open")).unwrap(), Some(true));
        assert_eq!(open_of(Some("resolved")).unwrap(), Some(false));
        assert!(open_of(Some("firing")).is_err());
    }
}
