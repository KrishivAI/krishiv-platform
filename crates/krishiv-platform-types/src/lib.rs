// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform API types (layer 0): resource ids and their prefixes, the error object with its `code` list,
//! the support id, and the paging types (`api.md` sections 1 and 2), the [`clock`] of decisions, the registry of
//! audit actions ([`AUDIT_ACTIONS`]), the money and credit types, the [`log`] field list and content
//! wrapper, what an event takes away ([`Revocation`]), the program certificates a compute member's engine takes
//! ([`AdminTrust`]), the closed registry of product-analytics [`events`], and the mask of the literals of an SQL text
//! ([`sql_mask`]).
//!
//! No store, no HTTP, no async runtime, no I/O: every other platform crate and the closed repository share it.
//! No floating-point arithmetic either: `clippy::float_arithmetic` is denied for the whole crate.

#![deny(clippy::float_arithmetic)]

mod admin_trust;
mod audit;
pub mod clock;
pub mod doctor;
mod error;
pub mod events;
pub mod flags;
mod id;
pub mod log;
mod money;
pub mod names;
pub mod opaque;
mod page;
mod parameter;
mod principal;
mod revocation;
mod secret;
pub mod secret_match;
pub mod sql_mask;
mod support;

pub use admin_trust::AdminTrust;
pub use audit::{
    AUDIT_ACTION_MAX, AUDIT_ACTIONS, AuditAction, AuditField, AuditRecordId, AuditRecords,
    NotAnAuditRecordId, audit_action,
};
pub use error::{
    ApiError, ErrorBody, ErrorCode, ErrorDetails, ErrorEnvelope, FieldProblem, Hidden, HiddenObject,
};
pub use id::{
    AccessRequestId, AgentCredentialId, AlertId, BackfillId, BackupId, BranchId, BudgetId,
    CatalogId, CdcSlotId, ComputeId, ComputePolicyId, ConnectionId, ContextItemId, CredentialId,
    DashboardId, ExternalLocationId, FileId, FileWriteHandleId, GitCopyId, GitOperationId, GrantId,
    ID_ALPHABET, ID_BODY_CLASS, ID_BODY_LEN, ID_KINDS, IdError, IdKind, IngestStreamId, JobId,
    KernelId, McpClientId, NotebookSessionId, NoticeId, OidcProviderId, OperationId, OrgId,
    PersonId, PipelineId, PipelineUpdateId, PipelineVersionId, PlatformId, ProjectDeploymentId,
    ProjectPlanId, ProposalId, ReportTokenId, ResultShareId, ResyncRequestId, RunId, SandboxId,
    SavedQueryId, ServicePrincipalId, SessionId, StatementId, StorageCredentialId, TableId,
    TagAssignmentId, TagId, TagPolicyId, TeamId, TokenId, TriggerId, TrustRuleId, VolumeId,
    WebhookId, WorkspaceId, has_id_form,
};
pub use money::{
    CREDIT_MS_MILLI_PER_CREDIT, CREDIT_MS_MILLI_PER_MICRO_CREDIT, Cents, CreditMsMilli, Currency,
    MICRO_CREDITS_PER_CREDIT, MicroCredits, MilliCreditsPerHour, MoneyError,
    UNIT_PRICE_MAX_INTEGER_DIGITS, UNIT_PRICE_MAX_SCALE, UNIT_PRICE_MAX_TEXT, UnitPrice,
};
pub use page::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, Page, PageRequest, PageSize, PageToken};
pub use parameter::{ParamType, ParamValue, Parameters};
pub use principal::{PrincipalKind, PrincipalRef};
pub use revocation::Revocation;
pub use secret::Secret;
pub use support::{SupportId, SupportIdError};
