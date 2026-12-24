// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The outbox events of a proposal's changes (`proposal.approved` and the rest).

use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::{StoreError, TenantTx};
use serde_json::{Value, json};
use uuid::Uuid;

use super::store::ProposalRow;

/// Writes the event `kind` for `row`, as it stands after the change, with `actor` saying who made it.
///
/// The data is ids and states: nothing the proposer wrote.
///
/// # Errors
/// The store failed.
pub async fn emit(
    tx: &mut TenantTx,
    workspace: Uuid,
    kind: &str,
    row: &ProposalRow,
    actor: &Value,
) -> Result<(), StoreError> {
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: kind.to_owned(),
            workspace_id: Some(workspace),
            subject_type: "proposal".to_owned(),
            subject_id: row.id,
            seq: row.version,
            actor: actor.to_string(),
            data: json!({ "id": row.id, "state": row.state, "proposer_id": row.proposer_id })
                .to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}
