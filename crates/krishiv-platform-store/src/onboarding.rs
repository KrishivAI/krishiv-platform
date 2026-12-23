// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The onboarding state (AO1-2): each step computed on read from the install's own records, in the caller's
//! workspace transaction. No table holds a step, so no call can mark one done; a step turns done only when its
//! record exists. The one thing written here is the caller's own choice to hide the page
//! (`member_preferences`, key [`DISMISSED`]).
//!
//! `data_connected` is done when AO1-5's sample install is `installed` in the workspace (`sample_installs`) and one of
//! the tables it names is live (a sample whose tables a person dropped is absent again); the
//! workspace's connections and external tables (CAT-A) are not in the store yet and join it when they are. The
//! page's other two fields are [`sample`] and [`dismissed`].

use jiff::Timestamp;
use sqlx::Row as _;
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// The member preference that hides the setup page for one person in one workspace.
pub const DISMISSED: &str = "onboarding.dismissed";

/// The event a step's turn appends. Its data is one person's steps, so no webhook ever carries it
/// ([`crate::webhooks::pending`]).
pub const CHANGED: &str = "onboarding.changed";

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

/// The workspace's sample, as the setup page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleState {
    /// No sample, or one whose tables were all dropped.
    Absent,
    /// An install runs.
    Installing,
    /// Installed, with a live table.
    Installed,
    /// The last install failed.
    Failed,
}

/// The workspace's sample install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Where it stands.
    pub state: SampleState,
    /// The install's operation, while one runs or after it failed.
    pub operation: Option<Uuid>,
}

/// Reads the sample install of the workspace `tx` holds.
///
/// # Errors
/// A database refusal, or a stored state this build does not know ([`StoreError::Schema`]).
pub async fn sample(tx: &mut TenantTx) -> Result<Sample, StoreError> {
    let row = sqlx::query(
        "SELECT s.state, s.operation_id, \
                EXISTS (SELECT 1 FROM objects o WHERE o.id = ANY(s.table_ids) AND o.deleted_at IS NULL) AS live \
         FROM sample_installs s \
         WHERE s.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid",
    )
    .fetch_optional(&mut **tx)
    .await?;
    let absent = Sample {
        state: SampleState::Absent,
        operation: None,
    };
    let Some(row) = row else {
        return Ok(absent);
    };
    let operation: Option<Uuid> = row.try_get("operation_id")?;
    let state: String = row.try_get("state")?;
    Ok(match state.as_str() {
        "installing" => Sample {
            state: SampleState::Installing,
            operation,
        },
        "failed" => Sample {
            state: SampleState::Failed,
            operation,
        },
        "installed" if row.try_get("live")? => Sample {
            state: SampleState::Installed,
            operation: None,
        },
        "installed" => absent,
        other => {
            return Err(StoreError::Schema(format!(
                "sample_installs holds the unknown state `{other}`"
            )));
        }
    })
}

/// Whether `principal` hid the setup page in the workspace `tx` holds.
///
/// # Errors
/// A database refusal.
pub async fn dismissed(tx: &mut TenantTx, principal: Uuid) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM member_preferences \
         WHERE workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND principal_id = $1 AND key = $2 AND value = 'true'::jsonb)",
    )
    .bind(principal)
    .bind(DISMISSED)
    .fetch_one(&mut **tx)
    .await?)
}

/// Hides the setup page for `principal` in the workspace `tx` holds. Answers `false`, and writes nothing, when
/// the person has no membership of their own there: a preference belongs to a membership and goes with it.
///
/// # Errors
/// A database refusal.
pub async fn dismiss(tx: &mut TenantTx, principal: Uuid) -> Result<bool, StoreError> {
    let written = sqlx::query(
        "INSERT INTO member_preferences (org_id, workspace_id, principal_id, key, value) \
         SELECT m.org_id, m.workspace_id, m.principal_id, $2, 'true'::jsonb FROM workspace_members m \
         WHERE m.workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND m.principal_id = $1 \
         ON CONFLICT (org_id, workspace_id, principal_id, key) \
         DO UPDATE SET value = excluded.value, set_at = now()",
    )
    .bind(principal)
    .bind(DISMISSED)
    .execute(&mut **tx)
    .await?;
    Ok(written.rows_affected() > 0)
}

/// Undoes [`dismiss`]; nothing to undo is no error.
///
/// # Errors
/// A database refusal.
pub async fn restore(tx: &mut TenantTx, principal: Uuid) -> Result<(), StoreError> {
    sqlx::query(
        "DELETE FROM member_preferences \
         WHERE workspace_id = nullif(current_setting('krishiv.workspace_id', true), '')::uuid \
           AND principal_id = $1 AND key = $2",
    )
    .bind(principal)
    .bind(DISMISSED)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A step that a person's own audit record turns done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonStep {
    /// [`StepName::McpConnected`].
    McpConnected,
    /// [`StepName::FirstQuery`].
    FirstQuery,
}

/// Whether the record about to be written for `principal_id` is the one that turns `step` done. Call it in the
/// record's transaction, before the write: while the step is not done it holds a lock of the person's until the
/// transaction ends, so of two first records at once only one hears `true`.
///
/// # Errors
/// A database refusal.
pub async fn turns_done(
    tx: &mut TenantTx,
    principal_id: &str,
    step: PersonStep,
) -> Result<bool, StoreError> {
    if person_step_done(tx, principal_id, step).await? {
        return Ok(false);
    }
    lock_person(tx, principal_id).await?;
    Ok(!person_step_done(tx, principal_id, step).await?)
}

/// Makes a later change of the person's setup page in the workspace `tx` holds wait until this transaction ends, so
/// the events of one page commit in the order of their [`next_seq`]. Taking it twice in one transaction is no error.
///
/// # Errors
/// A database refusal.
pub async fn lock_person(tx: &mut TenantTx, principal_id: &str) -> Result<(), StoreError> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('onboarding:' || \
         coalesce(current_setting('krishiv.workspace_id', true), '') || ':' || $1, 0))",
    )
    .bind(principal_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn person_step_done(
    tx: &mut TenantTx,
    principal_id: &str,
    step: PersonStep,
) -> Result<bool, StoreError> {
    let sql = match step {
        PersonStep::McpConnected => {
            "SELECT EXISTS (SELECT 1 FROM audit_records \
             WHERE action = 'mcp_token.issue' AND outcome = 'allowed' AND principal_id = $1)"
        }
        PersonStep::FirstQuery => {
            "SELECT EXISTS (SELECT 1 FROM audit_records \
             WHERE action = 'mcp_statement.run' AND outcome = 'allowed' AND principal_id = $1 \
               AND details ->> 'state' = 'finished')"
        }
    };
    Ok(sqlx::query_scalar(sql)
        .bind(principal_id)
        .fetch_one(&mut **tx)
        .await?)
}

/// The sequence number of a person's next `onboarding.changed` event: the database's clock in microseconds, as
/// no row of the subject's counts its changes.
///
/// # Errors
/// A database refusal.
pub async fn next_seq(tx: &mut TenantTx) -> Result<i64, StoreError> {
    Ok(
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
            .fetch_one(&mut **tx)
            .await?,
    )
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
