// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What a branch's create and discard leave behind: one audit record and one event each, in the change's transaction.

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{BranchId, PlatformId};
use serde_json::json;
use uuid::Uuid;

use crate::api::wire::dotted;
use crate::branches::{Branch, BranchScope};

/// What a change did to the branch. Each happens once in its life, so it has a number of its own in the branch's
/// events.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Act {
    Created,
    Discarded,
}

/// Who made a change.
#[derive(Clone, Copy)]
pub(crate) enum By<'a> {
    /// A caller of the API.
    Caller {
        /// The party the access decision was made for.
        party: &'a str,
        /// Its kind.
        kind: PrincipalKind,
        /// The caller's principal id.
        principal_id: Uuid,
        /// What the request sent about itself.
        recorder: &'a Recorder,
    },
    /// The platform's own work of this name: the record names no principal, its `details.actor` is the work.
    Work(&'static str),
}

/// Writes the audit record and the event of `act` on `branch`.
pub(crate) async fn left(
    tx: &mut TenantTx,
    by: By<'_>,
    act: Act,
    branch: &Branch,
) -> Result<(), StoreError> {
    let (action, event, seq) = match act {
        Act::Created => ("branch.create", "branch.created", 1),
        Act::Discarded => ("branch.discard", "branch.discarded", 2),
    };
    let id = BranchId::from_uuid(branch.id).to_string();
    let (scope, table_id) = match branch.scope {
        BranchScope::Workspace => ("workspace", None),
        BranchScope::Table { table_id } => ("table", Some(table_id.to_string())),
    };
    let table_name = branch.table.as_ref().map(|t| dotted(&t.names));
    let (work, actor) = match by {
        By::Caller { principal_id, .. } => {
            (None, json!({ "principal_id": principal_id.to_string() }))
        }
        By::Work(name) => (Some(name), json!({ "system": name })),
    };
    let details: Vec<(&str, &str)> = [
        ("actor", work),
        ("scope", Some(scope)),
        ("table_id", table_id.as_deref()),
        ("table_name", table_name.as_deref()),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.map(|v| (k, v)))
    .collect();
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        action,
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "branch",
        id: Some(&id),
        name: Some(branch.name.as_str()),
    });
    record.details = &details;
    if let By::Caller {
        party,
        kind,
        recorder,
        ..
    } = by
    {
        record.principal = Some(Party {
            id: party,
            name: None,
            kind,
        });
        recorder.fill(&mut record);
    }
    write_record(tx, &record).await?;
    let data = json!({
        "id": id, "name": branch.name.as_str(), "scope": scope, "table_id": table_id, "table_name": table_name,
    });
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: event.to_owned(),
            workspace_id: Some(branch.workspace_id),
            subject_type: "branch".to_owned(),
            subject_id: branch.id,
            seq,
            actor: actor.to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await
}
