// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit record of a refusal on the catalog's platform API: a caller who sees a securable and
//! lacks the right the route needs.

use jiff::Timestamp;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::ErrorCode;
use uuid::Uuid;

use crate::iceberg::trace::policy_ids;

/// One refusal.
pub(crate) struct Refusal<'a> {
    pub(crate) org: Uuid,
    pub(crate) workspace: Uuid,
    /// The audit action that was refused.
    pub(crate) action: &'static str,
    /// The right the caller lacks; `None` when no single right would let it through.
    pub(crate) privilege: Option<&'static str>,
    /// The policies that made it, when the caller has the right.
    pub(crate) policies: &'a [Uuid],
    /// The caller's wire id and kind.
    pub(crate) party: &'a (String, PrincipalKind),
    /// What it was refused on: its kind as the record writes it, and its id.
    pub(crate) kind: &'static str,
    pub(crate) id: &'a str,
    pub(crate) recorder: &'a Recorder,
}

impl Refusal<'_> {
    /// Writes it in a transaction of its own (the refused one is rolled back); repeats within a minute are counted.
    pub(crate) async fn record(&self, store: &Store, now: Timestamp) -> Result<(), StoreError> {
        let mut tx = store.workspace(self.org, self.workspace).await?;
        let reason = ErrorCode::PermissionDenied.as_str();
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            self.action,
            Outcome::Denied {
                chain: None,
                reason_class: Some(reason),
            },
        );
        record.principal = Some(Party {
            id: &self.party.0,
            name: None,
            kind: self.party.1,
        });
        record.object = Some(Object {
            kind: self.kind,
            id: Some(self.id),
            name: None,
        });
        record.privilege = self.privilege;
        let policies = policy_ids(self.policies);
        let details = [("policies", policies.as_str())];
        if !policies.is_empty() {
            record.details = &details;
        }
        self.recorder.fill(&mut record);
        let denial = Denial::Data {
            principal_id: &self.party.0,
            action: record.action,
            object_id: self.id,
            reason_class: reason,
        };
        let minute =
            Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now);
        if count_denial(&mut tx, &denial, minute, record.id).await? != Verdict::CountOnly {
            write_record(&mut tx, &record).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
