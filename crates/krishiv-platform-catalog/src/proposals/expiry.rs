// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The housekeeping that expires open proposals nobody decided on in time.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, RecordTable, write_record,
};
use krishiv_platform_store::{CrossOrgTx, Store, StoreError};
use krishiv_platform_types::{PlatformId, ProposalId};
use serde_json::json;
use uuid::Uuid;

use super::{events, store};

const NAME: &str = "catalog.expired_proposals";
const PROPOSALS_A_STEP: i64 = 500;

/// Expires the lapsed proposals, one workspace a step.
#[derive(Debug, Clone)]
pub struct ExpiredProposals {
    store: Store,
}

impl ExpiredProposals {
    /// The work on `store`.
    #[must_use]
    pub const fn new(store: Store) -> Self {
        Self { store }
    }

    async fn step(&self, tx: &mut CrossOrgTx) -> Result<Step, StoreError> {
        // The database's clock decides, as it does when a person accepts.
        let first: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT org_id, workspace_id FROM proposals \
             WHERE state = 'open' AND expires_at <= statement_timestamp() \
             ORDER BY expires_at, org_id, workspace_id LIMIT 1",
        )
        .fetch_optional(&mut **tx)
        .await?;
        let Some((org, workspace)) = first else {
            return Ok(Step::Done);
        };
        let mut own = self.store.workspace(org, workspace).await?;
        let lapsed = store::expire(&mut own, PROPOSALS_A_STEP).await?;
        let actor = json!({ "system": NAME });
        for row in &lapsed {
            let id = ProposalId::from_uuid(row.id).to_string();
            let mut record = AuditRecord::new(
                Uuid::new_v4(),
                RecordTable::Workspace,
                "proposal.expire",
                Outcome::Allowed,
            );
            record.object = Some(Object {
                kind: ProposalId::KIND.name,
                id: Some(&id),
                name: None,
            });
            write_record(&mut own, &record).await?;
            events::emit(&mut own, workspace, "proposal.expired", row, &actor).await?;
        }
        own.commit().await?;
        // A step that expired nothing (another writer was first) ends the run: asking again could spin.
        Ok(if lapsed.is_empty() {
            Step::Done
        } else {
            Step::More
        })
    }
}

impl Work for ExpiredProposals {
    fn name(&self) -> &'static str {
        NAME
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_mins(1)
    }

    fn run<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(self.step(tx))
    }
}

/// The work this module gives the housekeeping loop.
#[must_use]
pub fn proposal_work(store: &Store) -> Vec<Arc<dyn Work>> {
    vec![Arc::new(ExpiredProposals::new(store.clone()))]
}
