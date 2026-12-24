// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The router's address table, the writer's side: [`publish`] derives a compute's rows from its row and its
//! live members and writes only those that changed, each with the table's next version, in the transaction that
//! made the change.
//!
//! **Who calls it.** Every transaction that changes a field the router reads, after it locked the compute's claim
//! row (the lock order of [`crate::claims`]), as its last step before the commit: the pass's fenced transactions,
//! `ask_start`, `ask_stop`; the API's `DELETE` and `PATCH` when they arrive. The claim row makes the writers of one
//! compute take turns, so the compared rows are the last ones written; the counter's row lock makes versions commit
//! in order with no gap. Every pass compares once more when it ends, so a missed caller is seen within one timer.
//!
//! **Three names a compute**: `<compute label>` for Spark Connect, `<compute label>-f` for Flight SQL and
//! `<compute label>-http` for the statement API over HTTPS (HQ14-1); all lead to the member's one address, since the
//! engine serves the three on one listener. A `job` or `pipeline` compute and a
//! `registered` one have no router name. Names are stored without the install's domain.
//!
//! A deleted compute is `deleted` while members drain; with none left its names are removed (the stream's `remove`).
//!
//! `allowlist_ref` is the workspace's list ([`crate::allowlist`]), null before its first save; a save rewrites every
//! row of the workspace ([`put_allowlist`]). `wake` is `on_connect` until `PATCH {wake}`.

use krishiv_platform_store::StoreError;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::allowlist::{self, Allowlist};
use crate::claims::ComputeKey;
use crate::compute_state::{ComputeView, LastEnded, LiveMember, RouterState, derive};
use crate::member::MemberState;
use crate::wake_route::{FLIGHT_SQL_SUFFIX, STATEMENTS_SUFFIX};

/// The `LISTEN` channel a changed table notifies (at commit, empty payload).
pub const CHANNEL: &str = "krishiv_router_table";

/// A member as a target reads it.
#[derive(Debug, Clone)]
struct Member {
    id: String,
    state: MemberState,
    accepts_new: bool,
    address: Option<String>,
}

/// `host:port` as the target's two fields; an IPv6 literal loses its brackets. `None` when it is neither.
fn host_port(address: &str) -> Option<(&str, u16)> {
    let (host, port) = address.rsplit_once(':')?;
    let host = match host.strip_prefix('[') {
        Some(h) => h.strip_suffix(']')?,
        None if host.contains(':') => return None,
        None => host,
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port.parse().ok()?))
}

/// The targets: members that serve or drain and have an address, in the given order.
fn targets(members: &[Member]) -> Vec<Value> {
    members
        .iter()
        .filter(|m| matches!(m.state, MemberState::Running | MemberState::Draining))
        .filter_map(|m| {
            let (host, port) = host_port(m.address.as_deref()?)?;
            Some(json!({
                "member_id": m.id,
                "address": host,
                "port": port,
                "weight": 0,
                "accepts_new": m.accepts_new,
                // True once the member's engine version reports RN1; none does yet.
                "proxy_protocol": false,
            }))
        })
        .collect()
}

/// The rows' content.
fn content(
    k: &ComputeKey,
    state: RouterState,
    start_refusal: Option<&str>,
    members: &[Member],
    allowlist_ref: &Value,
) -> Value {
    json!({
        "org_id": k.org_id.to_string(),
        "workspace_id": k.workspace_id.to_string(),
        "compute_id": k.compute_id.to_string(),
        "state": state.as_str(),
        "start_refusal": start_refusal,
        "wake": "on_connect",
        "targets": targets(members),
        "allowlist_ref": allowlist_ref,
    })
}

/// Writes the compute's changed router rows with their versions, and notifies [`CHANNEL`]. Nothing is written, and
/// no version taken, when no row changed. Returns how many did.
///
/// The caller holds the compute's claim row and commits next: a changed row takes the install's one counter lock.
///
/// # Errors
/// A stored word that does not parse, or the database.
pub async fn publish(tx: &mut PgConnection, k: &ComputeKey) -> Result<usize, StoreError> {
    // Held shared to the commit, so a list saved meanwhile is never overwritten with an older one. Taken before
    // anything here touches the counter, the order a save takes the two in.
    allowlist::lock_shared(&mut *tx, k).await?;
    let Some(wanted) = wanted(&mut *tx, k).await? else {
        return Ok(0);
    };
    let stored = sqlx::query!(
        "SELECT name, content::text AS \"content!\" FROM router_rows \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut old = Map::new();
    for r in stored {
        old.insert(r.name, parse(&r.content)?);
    }
    let mut changed = 0;
    for (name, row) in &wanted {
        if old.remove(name).as_ref() == Some(row) {
            continue;
        }
        write(&mut *tx, k, name, row).await?;
        changed += 1;
    }
    for name in old.keys() {
        change(&mut *tx, k, name, None).await?;
        sqlx::query!(
            "DELETE FROM router_rows WHERE org_id = $1 AND workspace_id = $2 AND name = $3",
            k.org_id,
            k.workspace_id,
            name,
        )
        .execute(&mut *tx)
        .await?;
        changed += 1;
    }
    notify(&mut *tx, changed).await?;
    Ok(changed)
}

/// Puts the saved `list` into every router row of the workspace (§4.2: one version a row) and notifies [`CHANNEL`].
/// The caller holds [`allowlist::lock`], so no other writer of the workspace's rows is between its read and its
/// commit, and commits next. Returns how many rows changed.
pub(crate) async fn put_allowlist(
    tx: &mut PgConnection,
    org_id: Uuid,
    workspace_id: Uuid,
    list: &Allowlist,
) -> Result<usize, StoreError> {
    let wanted = list.router_ref();
    let stored = sqlx::query!(
        "SELECT name, compute_id, content::text AS \"content!\" FROM router_rows \
         WHERE org_id = $1 AND workspace_id = $2 ORDER BY name",
        org_id,
        workspace_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut changed = 0;
    for r in stored {
        let mut row = parse(&r.content)?;
        row["allowlist_ref"] = wanted.clone();
        let k = ComputeKey {
            org_id,
            workspace_id,
            compute_id: r.compute_id,
        };
        write(&mut *tx, &k, &r.name, &row).await?;
        changed += 1;
    }
    notify(&mut *tx, changed).await?;
    Ok(changed)
}

async fn notify(tx: &mut PgConnection, changed: usize) -> Result<(), StoreError> {
    if changed > 0 {
        sqlx::query!("SELECT pg_notify($1, '')", CHANNEL)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// Writes a changed row and its change, at the next version.
async fn write(
    tx: &mut PgConnection,
    k: &ComputeKey,
    name: &str,
    row: &Value,
) -> Result<(), StoreError> {
    let version = change(&mut *tx, k, name, Some(row)).await?;
    sqlx::query!(
        "INSERT INTO router_rows (org_id, workspace_id, compute_id, name, content, version) \
         VALUES ($1, $2, $3, $4, $5::text::jsonb, $6) \
         ON CONFLICT (org_id, workspace_id, name) \
         DO UPDATE SET content = excluded.content, version = excluded.version",
        k.org_id,
        k.workspace_id,
        k.compute_id,
        name,
        row.to_string(),
        version,
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

pub(crate) fn parse(text: &str) -> Result<Value, StoreError> {
    serde_json::from_str(text).map_err(|e| StoreError::Refused(format!("router table: {e}")))
}

/// Takes the next version and writes the change.
async fn change(
    tx: &mut PgConnection,
    k: &ComputeKey,
    name: &str,
    row: Option<&Value>,
) -> Result<i64, StoreError> {
    let version = sqlx::query_scalar!("UPDATE router_table_version SET v = v + 1 RETURNING v")
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query!(
        "INSERT INTO router_changes (org_id, workspace_id, version, name, content) \
         VALUES ($1, $2, $3, $4, $5::text::jsonb)",
        k.org_id,
        k.workspace_id,
        version,
        name,
        row.map(Value::to_string),
    )
    .execute(&mut *tx)
    .await?;
    Ok(version)
}

/// The compute's names and content as they should be; `None` when the compute row is gone.
async fn wanted(
    tx: &mut PgConnection,
    k: &ComputeKey,
) -> Result<Option<Vec<(String, Value)>>, StoreError> {
    let Some(c) = sqlx::query!(
        "SELECT c.kind, c.backend, c.endpoint_label, c.desired_state, c.stop_reason, c.start_refusal, \
             c.deleted_at IS NOT NULL AS \"deleted!\", w.endpoint_label AS workspace_label, w.region \
         FROM computes c JOIN workspaces w ON w.org_id = c.org_id AND w.id = c.workspace_id \
         WHERE c.org_id = $1 AND c.workspace_id = $2 AND c.id = $3",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    if c.backend == "registered" || matches!(c.kind.as_str(), "job" | "pipeline") {
        return Ok(Some(Vec::new()));
    }
    let word = |e: crate::ParseError| StoreError::Refused(format!("computes: {e}"));
    let members = sqlx::query!(
        "SELECT id, state, accepts_new, address FROM compute_members \
         WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND state NOT IN ('stopped', 'failed') \
         ORDER BY created_at, id",
        k.org_id,
        k.workspace_id,
        k.compute_id,
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|r| {
        Ok(Member {
            id: r.id.to_string(),
            state: r.state.parse().map_err(word)?,
            accepts_new: r.accepts_new,
            address: r.address,
        })
    })
    .collect::<Result<Vec<_>, StoreError>>()?;
    if c.deleted && members.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let live: Vec<LiveMember> = members
        .iter()
        .map(|m| LiveMember {
            state: m.state,
            accepts_new: m.accepts_new,
        })
        .collect();
    let state = derive(&ComputeView {
        deleted: c.deleted,
        desired: c.desired_state.parse().map_err(word)?,
        stop_reason: c
            .stop_reason
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(word)?,
        members: &live,
        // With no live member the router's state is `desired_state`'s whatever ended last: a failed member's restart
        // is due exactly while the compute should run (rows 7 and 9 are both `starting`, 8 and 10 both `stopped`).
        last_ended: LastEnded::NotFailed,
    })
    .router;
    let list = allowlist::read(&mut *tx, k.org_id, k.workspace_id).await?;
    let row = content(
        k,
        state,
        c.start_refusal.as_deref(),
        &members,
        &list.router_ref(),
    );
    let zone = format!("{}.{}", c.workspace_label, c.region).to_ascii_lowercase();
    Ok(Some(vec![
        (format!("{}.{zone}", c.endpoint_label), row.clone()),
        (
            format!("{}{FLIGHT_SQL_SUFFIX}.{zone}", c.endpoint_label),
            row.clone(),
        ),
        (
            format!("{}{STATEMENTS_SUFFIX}.{zone}", c.endpoint_label),
            row,
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_a_host_and_a_port() {
        assert_eq!(host_port("10.0.0.7:15002"), Some(("10.0.0.7", 15002)));
        assert_eq!(host_port("[::1]:15002"), Some(("::1", 15002)));
        assert_eq!(host_port("engine:1"), Some(("engine", 1)));
        for bad in [
            "10.0.0.7",
            ":15002",
            "::1:15002",
            "[::1:15002",
            "h:70000",
            "h:",
            "[]:1",
        ] {
            assert_eq!(host_port(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_members_that_serve_or_drain_are_targets() {
        let m = |id: &str, state, address: Option<&str>| Member {
            id: id.to_owned(),
            state,
            accepts_new: state == MemberState::Running,
            address: address.map(str::to_owned),
        };
        let t = targets(&[
            m("a", MemberState::Starting, Some("h:1")),
            m("b", MemberState::Draining, Some("h:2")),
            m("c", MemberState::Running, Some("h:3")),
            m("d", MemberState::Running, None),
        ]);
        let seen: Vec<_> = t
            .iter()
            .map(|t| {
                (
                    t["member_id"].as_str(),
                    t["port"].as_u64(),
                    t["accepts_new"].as_bool(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (Some("b"), Some(2), Some(false)),
                (Some("c"), Some(3), Some(true))
            ]
        );
    }
}
