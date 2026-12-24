// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The workspace's network allowlist (`router.md` §10, X12): `GET` and `PUT /api/v1/w/{ws}/network/allowlist` and
//! `POST .../network/allowlist:test`, all `MANAGE` on the workspace, which the route's own access check decides.
//! The stored list and its way into the router's rows are [`crate::allowlist`]'s.
//!
//! **`GET`** before the first save answers mode `off`, no entries and `version` 0, so `If-Match: "0"` is the first
//! save's condition.
//!
//! **`PUT`** replaces the whole list, with `If-Match` = the `version` (stale: `412`
//! `KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT`; absent or `*`: the last write wins, ADR 0052 §2 rule 3). The body is
//! checked whole before the version: every bad entry is named in one `400` `KRISHIV_NETWORK_ALLOWLIST_INVALID`, as is
//! a network given twice or a list over [`MAX_ENTRIES`]. An empty list in mode `allowlist` refuses every public
//! connection, so it is `400` `KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL` without `confirm: true` (§6.1). A save
//! that changes nothing writes nothing: the version stays, no router row moves and no record is written *(mine)*.
//! Otherwise the list, the router's rows and the audit record `network.allowlist.update`, whose changes are the mode
//! and one `entries` change per entry added, removed or given another label, commit together.
//!
//! **`:test`** answers what the router would do with a public connection from an address under the saved list (§6.2).
//! It answers for the list alone: not whether a compute is there, nor for a private link.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use axum::Extension;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::{ApiJson, Caller, ETag, HttpError, IfMatch};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{
    AuditRecord, Change, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_types::{
    ApiError, FieldProblem, PersonId, PlatformId, ServicePrincipalId, SupportId, WorkspaceId,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::create::bad_field;
use super::read::workspace;
use super::{ComputeApi, caller, internal, invalid};
use crate::allowlist::{self, Allowlist, Entry, MAX_ENTRIES, Mode, Network};

/// `KRISHIV_NETWORK_ALLOWLIST_INVALID` (`router.md` §11): an entry that is no network, one given twice, too many.
pub const KRISHIV_NETWORK_ALLOWLIST_INVALID: &str = "KRISHIV_NETWORK_ALLOWLIST_INVALID";
/// `KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL` (§11): an empty list in mode `allowlist`, not confirmed.
pub const KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL: &str =
    "KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL";
/// `KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT` (§11): the list changed since it was read.
pub const KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT: &str =
    "KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT";

/// The audit action of a save (§11).
pub(super) const UPDATE_ACTION: &str = "network.allowlist.update";

/// The longest label, in characters *(mine)*.
const LABEL_MAX: usize = 100;

/// `mode`: what a public connection needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAllowlistMode {
    /// Nothing: every address is let in.
    Off,
    /// An address one of the entries holds.
    Allowlist,
    /// Every public connection is refused; only a private link is let in.
    PrivateLinkOnly,
}

impl From<Mode> for NetworkAllowlistMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Off => Self::Off,
            Mode::Allowlist => Self::Allowlist,
            Mode::PrivateLinkOnly => Self::PrivateLinkOnly,
        }
    }
}

impl From<NetworkAllowlistMode> for Mode {
    fn from(mode: NetworkAllowlistMode) -> Self {
        match mode {
            NetworkAllowlistMode::Off => Self::Off,
            NetworkAllowlistMode::Allowlist => Self::Allowlist,
            NetworkAllowlistMode::PrivateLinkOnly => Self::PrivateLinkOnly,
        }
    }
}

/// One network of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkAllowlistEntry {
    /// An IPv4 or IPv6 network, as `203.0.113.0/24` or `2001:db8::/32`; a bare address is that one host, and is
    /// answered with its prefix. No bits may be set after the prefix.
    pub cidr: String,
    /// A note on it, at most 100 characters.
    #[serde(default)]
    pub label: String,
}

/// The workspace's network allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NetworkAllowlist {
    /// What a public connection needs.
    pub mode: NetworkAllowlistMode,
    /// The networks, in order of address. Kept, and not asked, in the other two modes.
    pub entries: Vec<NetworkAllowlistEntry>,
    /// The list's version, also the `ETag`; 0 before the first save.
    pub version: i64,
}

/// A whole new list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkAllowlistPut {
    /// What a public connection needs.
    pub mode: NetworkAllowlistMode,
    /// The networks, at most 200, each once.
    pub entries: Vec<NetworkAllowlistEntry>,
    /// `true` to save an empty list in mode `allowlist`, which refuses every public connection.
    #[serde(default)]
    pub confirm: bool,
}

/// An address to check.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkAllowlistTest {
    /// An IPv4 or IPv6 address.
    pub address: String,
}

/// What the saved list does with a public connection from the address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NetworkAllowlistTested {
    /// The address, in its one form.
    pub address: String,
    /// Whether the list lets it in.
    pub allowed: bool,
    /// The narrowest entry that holds the address, whatever the mode; null when none does.
    pub matched: Option<String>,
    /// The mode it was checked in.
    pub mode: NetworkAllowlistMode,
    /// The list's version.
    pub version: i64,
}

/// `GET /api/v1/w/{ws}/network/allowlist`.
pub(super) async fn get(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    answer(&saved(&api, caller, named(path)?).await?)
}

/// `PUT /api/v1/w/{ws}/network/allowlist`.
pub(super) async fn put(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    support: Option<Extension<SupportId>>,
    path: Result<Path<String>, PathRejection>,
    if_match: IfMatch,
    ApiJson(body): ApiJson<NetworkAllowlistPut>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let workspace_id = named(path)?;
    let mode = Mode::from(body.mode);
    let entries = checked(&body.entries)?;
    if mode == Mode::Allowlist && entries.is_empty() && !body.confirm {
        return Err(HttpError(
            ApiError::invalid_fields(
                "An empty list in mode `allowlist` refuses every public connection.",
                vec![problem("entries", "the list is empty")],
            )
            .with_class(KRISHIV_NETWORK_ALLOWLIST_EMPTY_REFUSES_ALL, None)
            .with_hint("Add a network, or send `confirm: true` to refuse them all."),
        ));
    }
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    allowlist::lock(&mut tx, caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let before = allowlist::read(&mut tx, caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    if_match.check(version(&before)?).map_err(|HttpError(e)| {
        HttpError(e.with_class(KRISHIV_NETWORK_ALLOWLIST_VERSION_CONFLICT, None))
    })?;
    if before.mode == mode && before.entries == entries {
        tx.rollback().await.map_err(internal)?;
        return answer(&before);
    }
    let after = allowlist::replace(
        &mut tx,
        caller.org_id,
        workspace_id,
        mode,
        &entries,
        caller.principal_id,
    )
    .await
    .map_err(internal)?;
    let support = support.map(|Extension(id)| id.to_string());
    record(
        &mut tx,
        caller,
        workspace_id,
        &before,
        &after,
        support.as_deref(),
    )
    .await?;
    tx.commit().await.map_err(internal)?;
    answer(&after)
}

/// `POST /api/v1/w/{ws}/network/allowlist:test`.
pub(super) async fn test(
    State(api): State<ComputeApi>,
    caught: Option<Extension<Caller>>,
    path: Result<Path<String>, PathRejection>,
    ApiJson(body): ApiJson<NetworkAllowlistTest>,
) -> Result<Response, HttpError> {
    let caller = caller(caught)?;
    let workspace_id = named(path)?;
    let address: IpAddr = body.address.parse().map_err(|_| {
        bad_field(
            "address",
            "Write an IPv4 or IPv6 address, as `203.0.113.7` or `2001:db8::1`.",
        )
    })?;
    let list = saved(&api, caller, workspace_id).await?;
    Ok(ApiJson(tested(&list, address.to_canonical())).into_response())
}

/// The router's check of a public connection (§6.2), over the saved list.
fn tested(list: &Allowlist, address: IpAddr) -> NetworkAllowlistTested {
    let matched = list
        .entries
        .iter()
        .map(|e| e.network)
        .filter(|n| n.contains(address))
        .max_by_key(Network::prefix);
    NetworkAllowlistTested {
        address: address.to_string(),
        allowed: match list.mode {
            Mode::Off => true,
            Mode::Allowlist => matched.is_some(),
            Mode::PrivateLinkOnly => false,
        },
        matched: matched.map(|n| n.to_string()),
        mode: list.mode.into(),
        version: list.version,
    }
}

fn named(path: Result<Path<String>, PathRejection>) -> Result<Uuid, HttpError> {
    let Path(ws) = path.map_err(|r| invalid(r.body_text()))?;
    workspace(&ws)
}

async fn saved(
    api: &ComputeApi,
    caller: Caller,
    workspace_id: Uuid,
) -> Result<Allowlist, HttpError> {
    let mut tx = api
        .store
        .workspace(caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    let list = allowlist::read(&mut tx, caller.org_id, workspace_id)
        .await
        .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(list)
}

fn version(list: &Allowlist) -> Result<u64, HttpError> {
    u64::try_from(list.version).map_err(internal)
}

fn answer(list: &Allowlist) -> Result<Response, HttpError> {
    let body = NetworkAllowlist {
        mode: list.mode.into(),
        entries: list
            .entries
            .iter()
            .map(|e| NetworkAllowlistEntry {
                cidr: e.network.to_string(),
                label: e.label.clone(),
            })
            .collect(),
        version: list.version,
    };
    Ok((ETag(version(list)?), ApiJson(body)).into_response())
}

fn problem(field: impl Into<String>, problem: impl Into<String>) -> FieldProblem {
    FieldProblem {
        field: field.into(),
        problem: problem.into(),
    }
}

/// The entries in the stored order, or every one that cannot be stored.
fn checked(given: &[NetworkAllowlistEntry]) -> Result<Vec<Entry>, HttpError> {
    let refused = |problems| {
        Err(HttpError(
            ApiError::invalid_fields("The list has entries that cannot be saved.", problems)
                .with_class(KRISHIV_NETWORK_ALLOWLIST_INVALID, None),
        ))
    };
    if given.len() > MAX_ENTRIES {
        return refused(vec![problem(
            "entries",
            format!("{} networks; a list has at most {MAX_ENTRIES}", given.len()),
        )]);
    }
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    let mut entries = Vec::with_capacity(given.len());
    for (at, entry) in given.iter().enumerate() {
        if entry.label.chars().count() > LABEL_MAX || entry.label.chars().any(char::is_control) {
            problems.push(problem(
                format!("entries[{at}].label"),
                format!("at most {LABEL_MAX} characters, none of them a control character"),
            ));
        }
        match Network::parse(&entry.cidr) {
            Err(e) => problems.push(problem(format!("entries[{at}].cidr"), e.to_string())),
            Ok(network) if !seen.insert(network) => problems.push(problem(
                format!("entries[{at}].cidr"),
                format!("`{network}` is in the list already"),
            )),
            Ok(network) => entries.push(Entry {
                network,
                label: entry.label.clone(),
            }),
        }
    }
    if !problems.is_empty() {
        return refused(problems);
    }
    // `cidr`'s own order in the database: the family, the address, then the prefix. So an unchanged list compares
    // equal to the stored one whatever order it was sent in.
    entries.sort_by_key(|e| e.network);
    Ok(entries)
}

/// One side of an `entries` change: the network, then its label.
fn change_text(network: Network, label: &str) -> String {
    if label.is_empty() {
        network.to_string()
    } else {
        format!("{network} {label}")
    }
}

/// The entries added, removed or given another label, in order of network: `(before, after)`.
fn changed_entries(before: &[Entry], after: &[Entry]) -> Vec<(Option<String>, Option<String>)> {
    let mut sides: BTreeMap<Network, (Option<&str>, Option<&str>)> = BTreeMap::new();
    for e in before {
        sides.entry(e.network).or_default().0 = Some(&e.label);
    }
    for e in after {
        sides.entry(e.network).or_default().1 = Some(&e.label);
    }
    sides
        .into_iter()
        .filter(|(_, (before, after))| before != after)
        .map(|(network, (before, after))| {
            let text = |label: Option<&str>| label.map(|l| change_text(network, l));
            (text(before), text(after))
        })
        .collect()
}

/// The save's audit record, in its transaction.
async fn record(
    tx: &mut TenantTx,
    caller: Caller,
    workspace_id: Uuid,
    before: &Allowlist,
    after: &Allowlist,
    support: Option<&str>,
) -> Result<(), HttpError> {
    let (kind, principal) = party(tx, caller.principal_id).await?;
    let workspace = WorkspaceId::from_uuid(workspace_id).to_string();
    let entries = changed_entries(&before.entries, &after.entries);
    let mut changes = Vec::with_capacity(entries.len() + 1);
    if before.mode != after.mode {
        changes.push(Change {
            field: "mode",
            before: Some(before.mode.as_str()),
            after: Some(after.mode.as_str()),
            secret: false,
        });
    }
    changes.extend(entries.iter().map(|(before, after)| Change {
        field: "entries",
        before: before.as_deref(),
        after: after.as_deref(),
        secret: false,
    }));
    let version = after.version.to_string();
    let details = [("version", version.as_str())];
    let mut record = AuditRecord::new(
        Uuid::now_v7(),
        RecordTable::Workspace,
        UPDATE_ACTION,
        Outcome::Allowed,
    );
    record.principal = Some(Party {
        id: &principal,
        name: None,
        kind,
    });
    record.object = Some(Object {
        kind: "workspace",
        id: Some(&workspace),
        name: None,
    });
    record.privilege = Some("MANAGE");
    record.changes = &changes;
    record.details = &details;
    record.support_id = support;
    write_record(tx, &record).await.map_err(internal)?;
    Ok(())
}

/// The caller's kind, read from its row, and the id a record names it by.
async fn party(tx: &mut TenantTx, id: Uuid) -> Result<(PrincipalKind, String), HttpError> {
    let kind = sqlx::query_scalar!("SELECT kind FROM principals WHERE id = $1", id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)?;
    let service = || ServicePrincipalId::from_uuid(id).to_string();
    Ok(match kind.as_deref() {
        Some("service") => (PrincipalKind::Service, service()),
        Some("agent") => (PrincipalKind::Agent, service()),
        _ => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn entry(cidr: &str, label: &str) -> Result<Entry, Box<dyn std::error::Error>> {
        Ok(Entry {
            network: Network::parse(cidr)?,
            label: label.to_owned(),
        })
    }

    #[test]
    fn the_test_answers_by_mode_and_names_the_narrowest_entry() -> TestResult {
        let mut list = Allowlist {
            id: Some(Uuid::new_v4()),
            version: 3,
            mode: Mode::Allowlist,
            entries: vec![entry("10.0.0.0/8", "")?, entry("10.1.0.0/16", "office")?],
        };
        let inside = tested(&list, "10.1.2.3".parse()?);
        assert!(inside.allowed);
        assert_eq!(inside.matched.as_deref(), Some("10.1.0.0/16"));
        let outside = tested(&list, "11.0.0.1".parse()?);
        assert!(!outside.allowed);
        assert_eq!(outside.matched, None);
        list.mode = Mode::Off;
        assert!(tested(&list, "11.0.0.1".parse()?).allowed);
        list.mode = Mode::PrivateLinkOnly;
        let private = tested(&list, "10.1.2.3".parse()?);
        assert!(!private.allowed, "an entry does not open this mode");
        assert_eq!(private.matched.as_deref(), Some("10.1.0.0/16"));
        Ok(())
    }

    #[test]
    fn the_changes_are_the_entries_added_removed_or_relabelled() -> TestResult {
        let before = [
            entry("10.0.0.0/8", "")?,
            entry("10.1.0.0/16", "office")?,
            entry("::1/128", "same")?,
        ];
        let after = [
            entry("10.1.0.0/16", "new office")?,
            entry("11.0.0.0/8", "")?,
            entry("::1/128", "same")?,
        ];
        let text = |s: &str| Some(s.to_owned());
        assert_eq!(
            changed_entries(&before, &after),
            [
                (text("10.0.0.0/8"), None),
                (text("10.1.0.0/16 office"), text("10.1.0.0/16 new office")),
                (None, text("11.0.0.0/8")),
            ]
        );
        assert!(changed_entries(&before, &before).is_empty());
        Ok(())
    }
}
