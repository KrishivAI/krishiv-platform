// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a write of a namespace or a table leaves behind: one audit
//! record and one outbox event, both in the write's own transaction, and for a write the access checker refused one
//! `denied` record and no event.
//!
//! - **The event's subject** is `object` with the securable's id and its row's `version`, as the trash's routes write
//!   theirs ([`crate::api::trash_routes`]), so a drop, its undrop and its purge are one sequence.
//! - **A refusal's record** is written in the call's own transaction, which has changed nothing yet: the check comes
//!   before any change, so nothing else commits with it. Equal refusals are counted, not written again ([`count_denial`]). When
//!   the record cannot be written the answer is that failure, not the `403`.
//! - **A `404` that hides something** is a refusal too and leaves the same record, which names what the caller does not
//!   see ([`unseen`]). For what is not there the same work is done and rolled back, so that neither the time nor a failure
//!   to record tells the two apart.
//! - **Both records name the token** the call was sent with: a refusal by a token's scope may be of a principal who
//!   holds the privilege.
//! - **A write a compute made names its work**: the compute, and the statement (`query_id`) or the job and its run
//!   (`details.job_id`, `details.run_id`) that ran there, when only one was open ([`crate::iceberg::cap::CalledFor`]).
//! - **A table's create** is recorded when the table goes live, in the swap's transaction: a stage that never commits is
//!   no table and leaves nothing.
//! - A property's key and value are the customer's own text: a record and an event hold only how many changed.
//!
//! A `403` that is not the access checker's (a write in the `system` catalog) leaves no record: it is the same for
//! every caller.

use jiff::Timestamp;
use krishiv_platform_api::CallerToken;
use krishiv_platform_store::outbox::{self, NewEvent};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{
    ErrorCode, PersonId, PlatformId, ServicePrincipalId, TagPolicyId, WorkspaceId,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::wire::dotted;
use crate::iceberg::cap::{OpenWork, Sent};
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::store::{CatalogRow, SchemaRow, TableRow, Writer};
use crate::iceberg::views::ViewRow;

/// A write of these routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    CreateSchema,
    UpdateSchema,
    DropSchema,
    DropTable,
    RenameTable,
    /// A table goes live: its first commit, at once or of a staged create.
    CreateTable,
    CommitTable,
    /// Only ever refused so far ([`crate::iceberg::register`]).
    RegisterTable,
    /// A read: only its refusal is recorded.
    LoadTable,
    CreateView,
    ReplaceView,
    DropView,
    RenameView,
    /// A read: only its refusal is recorded.
    LoadView,
}

impl Act {
    /// The audit registry's action.
    fn action(self) -> &'static str {
        match self {
            Self::CreateSchema => "schema.create",
            Self::UpdateSchema => "schema.update",
            Self::DropSchema => "schema.drop",
            Self::DropTable | Self::DropView => "object.drop",
            Self::RenameTable | Self::RenameView => "object.rename",
            Self::CreateTable | Self::CreateView => "object.create",
            Self::CommitTable => "table.commit",
            Self::RegisterTable => "object.register",
            Self::LoadTable => "table.read",
            Self::ReplaceView => "object.update",
            Self::LoadView => "view.read",
        }
    }

    /// The type of the event [`done`] writes; `None` for a commit, whose `table.committed` the swap writes itself with
    /// the commit's own number, and for what is never done here.
    fn event(self) -> Option<&'static str> {
        match self {
            Self::CreateSchema => Some("schema.created"),
            Self::UpdateSchema | Self::ReplaceView => Some("object.altered"),
            Self::DropSchema | Self::DropTable | Self::DropView => Some("object.dropped"),
            Self::RenameTable | Self::RenameView => Some("object.renamed"),
            Self::CreateTable | Self::CreateView => Some("object.created"),
            Self::CommitTable | Self::RegisterTable | Self::LoadTable | Self::LoadView => None,
        }
    }
}

/// The securable a write is about, by its name when the write was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Subject {
    kind: &'static str,
    id: Uuid,
    full_name: String,
}

impl Subject {
    pub(crate) fn workspace(id: Uuid, name: &str) -> Self {
        Self {
            kind: "workspace",
            id,
            full_name: name.to_owned(),
        }
    }

    /// Stands in for what is not there, in a record that is rolled back. Its id is new each time: with one id for all,
    /// a caller's concurrent calls would wait for one row of the counts.
    fn nothing() -> Self {
        Self {
            kind: "table",
            id: Uuid::new_v4(),
            full_name: "none".to_owned(),
        }
    }

    /// Its id as records name it: a workspace's as the API writes it, a securable's as its row's UUID.
    fn record_id(&self) -> String {
        match self.kind {
            "workspace" => WorkspaceId::from_uuid(self.id).to_string(),
            _ => self.id.to_string(),
        }
    }

    pub(crate) fn catalog(catalog: &CatalogRow) -> Self {
        Self {
            kind: "catalog",
            id: catalog.id,
            full_name: dotted(std::slice::from_ref(&catalog.name)),
        }
    }

    pub(crate) fn schema(catalog: &CatalogRow, schema: &SchemaRow) -> Self {
        Self {
            kind: "schema",
            id: schema.id,
            full_name: dotted(&[catalog.name.clone(), schema.name.clone()]),
        }
    }

    pub(crate) fn table(catalog: &CatalogRow, schema: &SchemaRow, table: &TableRow) -> Self {
        Self {
            kind: "table",
            id: table.id,
            full_name: table_name(catalog, schema, &table.name),
        }
    }

    pub(crate) fn view(catalog: &CatalogRow, schema: &SchemaRow, view: &ViewRow) -> Self {
        Self {
            kind: "view",
            id: view.id,
            full_name: table_name(catalog, schema, &view.name),
        }
    }

    pub(crate) fn metric_view(
        catalog: &CatalogRow,
        schema: &SchemaRow,
        id: Uuid,
        name: &str,
    ) -> Self {
        Self {
            kind: "metric_view",
            id,
            full_name: table_name(catalog, schema, name),
        }
    }

    /// The table `id` by the name step 1 of a commit found it under.
    pub(crate) fn table_named(id: Uuid, full_name: &str) -> Self {
        Self {
            kind: "table",
            id,
            full_name: full_name.to_owned(),
        }
    }
}

/// Who made the call, for its record.
#[derive(Debug, Clone)]
pub(crate) struct By<'a> {
    pub(crate) writer: Writer,
    /// The bearer token; `None` for a session.
    pub(crate) token: Option<CallerToken>,
    /// The client, address and user agent of the call.
    pub(crate) sent: Sent,
    pub(crate) support_id: &'a str,
}

impl By<'_> {
    /// Puts the call's token, client, address, user agent and support id on `record`.
    fn fill<'r>(&'r self, record: &mut AuditRecord<'r>, token: Option<&'r str>) {
        fill(record, token, &self.sent, self.support_id);
    }
}

/// Puts a call's token, client, address, user agent and support id on `record`.
fn fill<'r>(
    record: &mut AuditRecord<'r>,
    token: Option<&'r str>,
    sent: &'r Sent,
    support_id: &'r str,
) {
    record.token_id = token;
    record.client = sent.client;
    record.client_ip = sent.address;
    record.user_agent = sent.user_agent.as_deref();
    record.support_id = Some(support_id);
}

/// A table's or view's full name in `schema`.
pub(crate) fn table_name(catalog: &CatalogRow, schema: &SchemaRow, name: &str) -> String {
    dotted(&[catalog.name.clone(), schema.name.clone(), name.to_owned()])
}

/// The write's record and event ([`Act::event`]), in its transaction. `version` is the row's after the write; `facts` are in both, each
/// a text, a number or a yes or no, and never a property's key or value.
pub(crate) async fn done(
    tx: &mut TenantTx,
    by: By<'_>,
    act: Act,
    subject: &Subject,
    version: i64,
    facts: &[(&'static str, Value)],
) -> Result<(), StoreError> {
    let committer = Committer::Caller {
        principal: by.writer.principal,
        token: by.token,
    };
    done_by(
        tx,
        by.writer.workspace_id,
        (&committer, &by.sent, by.support_id),
        act,
        subject,
        version,
        facts,
    )
    .await
}

/// [`done`] of a write that may be the platform's own work: its record names no principal, `details.actor` is the
/// work and the event's actor is `{"system": <work>}`.
pub(crate) async fn done_by(
    tx: &mut TenantTx,
    workspace_id: Uuid,
    (by, sent, support_id): (&Committer, &Sent, &str),
    act: Act,
    subject: &Subject,
    version: i64,
    facts: &[(&'static str, Value)],
) -> Result<(), StoreError> {
    let (party, token) = match *by {
        Committer::Caller { principal, token } => (
            Some(party(tx, principal).await?),
            token.map(|t| t.0.to_string()),
        ),
        Committer::Work(_) => (None, None),
    };
    let id = subject.id.to_string();
    let work = sent.called_for.and_then(|c| c.work);
    let run = match work {
        Some(OpenWork::Run { job, run }) => {
            Some([("job_id", job.to_string()), ("run_id", run.to_string())])
        }
        Some(OpenWork::Statement(_)) | None => None,
    };
    let texts: Vec<(&str, String)> = by
        .work()
        .map(|name| ("actor", name.to_owned()))
        .into_iter()
        .chain(
            facts
                .iter()
                .map(|(k, v)| (*k, v.as_str().map_or_else(|| v.to_string(), str::to_owned))),
        )
        .chain(run.into_iter().flatten())
        .collect();
    let details: Vec<(&str, &str)> = texts.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let compute = sent
        .called_for
        .and_then(|c| c.compute)
        .map(|c| c.to_string());
    let statement = match work {
        Some(OpenWork::Statement(id)) => Some(id.to_string()),
        Some(OpenWork::Run { .. }) | None => None,
    };
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        act.action(),
        Outcome::Allowed,
    );
    record.principal = party.as_ref().map(|(kind, id)| Party {
        id,
        name: None,
        kind: *kind,
    });
    record.object = Some(Object {
        kind: subject.kind,
        id: Some(&id),
        name: Some(&subject.full_name),
    });
    record.details = &details;
    fill(&mut record, token.as_deref(), sent, support_id);
    record.compute_id = compute.as_deref();
    record.query_id = statement.as_deref();
    write_record(tx, &record).await?;

    let Some(event) = act.event() else {
        return Ok(());
    };
    let mut data = json!({ "id": id, "kind": subject.kind, "full_name": subject.full_name });
    for (key, value) in facts {
        data[*key] = value.clone();
    }
    outbox::append(
        tx,
        &NewEvent {
            id: Uuid::new_v4(),
            kind: event.to_owned(),
            workspace_id: Some(workspace_id),
            subject_type: "object".to_owned(),
            subject_id: subject.id,
            seq: version,
            actor: by.actor().to_string(),
            data: data.to_string(),
            schema: 1,
        },
    )
    .await?;
    Ok(())
}

/// The ids of `policies` as a record's detail `policies` holds them.
pub(crate) fn policy_ids(policies: &[Uuid]) -> String {
    let ids: Vec<String> = policies
        .iter()
        .map(|id| TagPolicyId::from_uuid(*id).to_string())
        .collect();
    ids.join(",")
}

/// The record of a refusal at `now`, committed: `tx` has changed nothing. `policies` are the ones that made it, if
/// any did.
pub(crate) async fn denied(
    mut tx: TenantTx,
    by: By<'_>,
    act: Act,
    subject: &Subject,
    privilege: &str,
    policies: &[Uuid],
    now: Timestamp,
) -> Result<(), StoreError> {
    let table = RecordTable::Workspace;
    let why = (privilege, policies);
    write_denied(&mut tx, table, &by, act, subject, why, now).await?;
    tx.commit().await
}

/// The record of a `404` at `now`, committed, when the call asked for `hidden`, which is there and which the caller does
/// not see. With nothing `hidden` the same is written and rolled back. `tx` has changed nothing; it is a transaction of
/// the organization, and `table` its table, when the call named no workspace of it.
pub(crate) async fn unseen(
    mut tx: TenantTx,
    table: RecordTable,
    by: By<'_>,
    act: Act,
    hidden: Option<Subject>,
    privilege: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let there = hidden.is_some();
    let subject = hidden.unwrap_or_else(Subject::nothing);
    let why = (privilege, &[][..]);
    write_denied(&mut tx, table, &by, act, &subject, why, now).await?;
    if there {
        tx.commit().await
    } else {
        tx.rollback().await
    }
}

/// Counts a refusal and, within the caps, writes its record. It is for want of `privilege`, or made by `policies`.
async fn write_denied(
    tx: &mut TenantTx,
    table: RecordTable,
    by: &By<'_>,
    act: Act,
    subject: &Subject,
    (privilege, policies): (&str, &[Uuid]),
    now: Timestamp,
) -> Result<(), StoreError> {
    let (kind, party) = party(tx, by.writer.principal).await?;
    let id = subject.record_id();
    let token = by.token.map(|t| t.0.to_string());
    let reason = ErrorCode::PermissionDenied.as_str();
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        table,
        act.action(),
        Outcome::Denied {
            chain: None,
            reason_class: Some(reason),
        },
    );
    record.principal = Some(Party {
        id: &party,
        name: None,
        kind,
    });
    record.object = Some(Object {
        kind: subject.kind,
        id: Some(&id),
        name: Some(&subject.full_name),
    });
    record.privilege = Some(privilege);
    let policies = policy_ids(policies);
    let details = [("policies", policies.as_str())];
    if !policies.is_empty() {
        record.details = &details;
    }
    by.fill(&mut record, token.as_deref());
    let denial = match table {
        RecordTable::Workspace => Denial::Data {
            principal_id: &party,
            action: record.action,
            object_id: &id,
            reason_class: reason,
        },
        RecordTable::Organization => Denial::OrgData {
            principal_id: &party,
            action: record.action,
            object_id: &id,
            reason_class: reason,
        },
    };
    let minute =
        Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now);
    if count_denial(tx, &denial, minute, record.id).await? != Verdict::CountOnly {
        write_record(tx, &record).await?;
    }
    Ok(())
}

/// The kind of the principal `id` and the id a record names it by.
pub(crate) async fn party(
    tx: &mut TenantTx,
    id: Uuid,
) -> Result<(PrincipalKind, String), StoreError> {
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let service = || ServicePrincipalId::from_uuid(id).to_string();
    Ok(match kind.as_deref() {
        Some("service") => (PrincipalKind::Service, service()),
        Some("agent") => (PrincipalKind::Agent, service()),
        _ => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
    })
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{AuditRecords, audit_action};

    use super::Act;

    const ALL: [Act; 14] = [
        Act::CreateSchema,
        Act::UpdateSchema,
        Act::DropSchema,
        Act::DropTable,
        Act::RenameTable,
        Act::CreateTable,
        Act::CommitTable,
        Act::RegisterTable,
        Act::LoadTable,
        Act::CreateView,
        Act::ReplaceView,
        Act::DropView,
        Act::RenameView,
        Act::LoadView,
    ];

    #[test]
    fn every_action_is_in_the_registry_and_only_a_read_leaves_no_allowed_record() {
        for act in ALL {
            let entry = audit_action(act.action());
            let records = entry.map(|e| e.records);
            let expected = match act {
                Act::LoadTable | Act::LoadView => AuditRecords::DeniedOnly,
                _ => AuditRecords::One,
            };
            assert_eq!(records, Some(expected), "{act:?}: {}", act.action());
        }
    }
}
