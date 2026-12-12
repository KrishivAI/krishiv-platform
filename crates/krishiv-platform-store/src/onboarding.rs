// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The onboarding state (AO1-2): each step computed on read from the install's own records, in the caller's
//! workspace transaction. No table holds a step and nothing here writes, so no call can mark one done; a step
//! turns done only when its record exists.
//!
//! `data_connected` is done when AO1-5's sample install is `installed` in the workspace (`sample_installs`) and one of
//! the tables it names is live (a sample whose tables a person dropped is absent again); the
//! workspace's connections and external tables (CAT-A) are not in the store yet and join it when they are. The
//! page's `sample` and `dismissed` fields are the route's (AO1-5, `member_preferences`), not this function's.

use jiff::Timestamp;
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// One of section 3a's five steps, in the page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepName {
    /// `install_settings` holds the organization's id (`init --no-link`, I11).
    Installed,
    /// The organization's row exists (setup redeem).
    Organization,
    /// An `mcp_token.issue` record of the caller in the workspace.
    McpConnected,
    /// A sample install or a connection in the workspace.
    DataConnected,
    /// A finished `mcp_statement.run` record of the caller in the workspace.
    FirstQuery,
}

impl StepName {
    /// The step's name in the route's body.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Organization => "organization",
            Self::McpConnected => "mcp_connected",
            Self::DataConnected => "data_connected",
            Self::FirstQuery => "first_query",
        }
    }

    /// The record the step reads, as the route's `from` text.
    #[must_use]
    pub const fn source(self) -> &'static str {
        match self {
            Self::Installed => "install_settings (init --no-link, I11)",
            Self::Organization => "the organization's row (setup redeem)",
            Self::McpConnected => "an MCP token issued to the caller",
            Self::DataConnected => "a sample install or a connection in the workspace",
            Self::FirstQuery => "an mcp_statement.run audit record of the caller",
        }
    }
}

/// One step: done when its record exists, `at` the earliest such record's time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Which step.
    pub step: StepName,
    /// When the step was done; `None` while it is not.
    pub at: Option<Timestamp>,
}

impl Step {
    /// Whether the step is done.
    #[must_use]
    pub const fn done(&self) -> bool {
        self.at.is_some()
    }
}

/// The caller's steps in one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingState {
    /// The workspace read.
    pub workspace_id: Uuid,
    /// The five steps, in [`StepName`]'s order.
    pub steps: [Step; 5],
}

/// Reads the onboarding state of `principal_id` in the workspace `tx` holds.
///
/// `mcp_connected` and `first_query` read only the caller's records (a person sees only their own); both take
/// records whose outcome is `allowed`, and `first_query` one whose `details.state` is `finished` (a statement that
/// failed or was cancelled is written with outcome `failed` or with another state).
///
/// # Errors
/// [`StoreError::Refused`] when `tx` is not a workspace transaction; a database refusal otherwise.
pub async fn onboarding_state(
    tx: &mut TenantTx,
    principal_id: &str,
) -> Result<OnboardingState, StoreError> {
    let row = sqlx::query!(
        r#"SELECT
             nullif(current_setting('krishiv.workspace_id', true), '') AS "workspace_id?",
             (SELECT (extract(epoch FROM set_at) * 1000000)::bigint FROM install_settings WHERE key = 'org_id')
               AS "installed?",
             (SELECT (extract(epoch FROM created_at) * 1000000)::bigint FROM organizations
               WHERE id = nullif(current_setting('krishiv.org_id', true), '')::uuid AND deleted_at IS NULL)
               AS "organization?",
             (SELECT (extract(epoch FROM min(at)) * 1000000)::bigint FROM audit_records
               WHERE action = 'mcp_token.issue' AND outcome = 'allowed' AND principal_id = $1)
               AS "mcp_connected?",
             (SELECT (extract(epoch FROM min(at)) * 1000000)::bigint FROM audit_records
               WHERE action = 'mcp_statement.run' AND outcome = 'allowed' AND principal_id = $1
                 AND details ->> 'state' = 'finished')
               AS "first_query?",
             (SELECT (extract(epoch FROM s.finished_at) * 1000000)::bigint FROM sample_installs s
               WHERE s.state = 'installed'
                 AND EXISTS (SELECT 1 FROM objects o WHERE o.id = ANY(s.table_ids) AND o.deleted_at IS NULL))
               AS "data_connected?""#,
        principal_id,
    )
    .fetch_one(&mut **tx)
    .await?;
    let workspace_id = row
        .workspace_id
        .ok_or_else(|| {
            StoreError::Refused(
                "the onboarding state is read in a workspace transaction".to_owned(),
            )
        })
        .and_then(|w| {
            Uuid::parse_str(&w).map_err(|_| {
                StoreError::Schema(format!("krishiv.workspace_id `{w}` is not a UUID"))
            })
        })?;
    let at = |us: Option<i64>| -> Result<Option<Timestamp>, StoreError> {
        us.map(|us| {
            Timestamp::from_microsecond(us)
                .map_err(|e| StoreError::Schema(format!("a record time out of range: {e}")))
        })
        .transpose()
    };
    Ok(OnboardingState {
        workspace_id,
        steps: [
            Step {
                step: StepName::Installed,
                at: at(row.installed)?,
            },
            Step {
                step: StepName::Organization,
                at: at(row.organization)?,
            },
            Step {
                step: StepName::McpConnected,
                at: at(row.mcp_connected)?,
            },
            Step {
                step: StepName::DataConnected,
                at: at(row.data_connected)?,
            },
            Step {
                step: StepName::FirstQuery,
                at: at(row.first_query)?,
            },
        ],
    })
}

/// I5's `setup`: whether the install's organization row exists, the record section 3a's `organization` step reads.
/// `install_settings` holding an organization id is not enough: `init` writes it before the person submits the
/// setup page. Two transactions of the application role, both rolled back: the first reads the id
/// (`install_settings` belongs to no organization, so it is opened for none), the second, the organization's,
/// reads the row.
///
/// # Errors
/// A database refusal, or a stored organization id that is not a UUID ([`StoreError::Schema`]).
pub async fn setup_done(store: &crate::Store) -> Result<bool, StoreError> {
    let mut tx = store.organization(Uuid::nil()).await?;
    let org = sqlx::query_scalar!("SELECT value FROM install_settings WHERE key = 'org_id'")
        .fetch_optional(&mut *tx)
        .await?;
    tx.rollback().await?;
    let Some(org) = org else {
        return Ok(false);
    };
    let org_id = Uuid::parse_str(&org).map_err(|_| {
        StoreError::Schema(format!("install_settings org_id `{org}` is not a UUID"))
    })?;
    let mut tx = store.organization(org_id).await?;
    let done = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1 AND deleted_at IS NULL) AS "done!""#,
        org_id,
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(done)
}
