// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Setup's compute `default`.
//!
//! The redeem transaction of setup, which makes the organization, the workspace `default` and the first person, also
//! makes in that workspace a compute named **`default`**, through [`ComputeApi::make_default`] in the same
//! transaction: size `XS`, profile `sql`, the engine setting of any new compute that names none, the install's default idle timeout and the
//! install's first backend. The first person is its owner (`owner_principal`), so holds `USE`, `RUN` and `MANAGE` on
//! it as any compute's creator does. The workspace's MCP compute (`workspace_agent_settings.default_mcp_compute_id`)
//! names it, and it is started at once: a person's `:start` (`start_cause` `start`, so the member's `start_kind` is
//! `person`). After that it is an ordinary compute: stop, resize, delete with `MANAGE` (a delete clears the MCP
//! compute). The audit record is `compute.create` with `actor` `system` and `reason` `setup`.
//!
//! No compute is made, and setup goes on, when the install offers no backend that the platform starts (none, or
//! only `registered`, which needs a server's URL) or no available size: the MCP answers `KRISHIV_MCP_NO_COMPUTE`
//! until an admin makes one and names it *(mine)*. `XS` is the size when the install offers it, else the first
//! available size of the list *(mine)*.
//!
//! `created_by` is the first person too (the column is a principal id and the person exists); the per-person
//! limit of 10 (not here yet) leaves this compute out by its name, which only this transaction takes.

use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{self, AuditRecord, Object, Outcome, RecordTable};
use krishiv_platform_types::{ApiError, ComputeId, PlatformId};
use uuid::Uuid;

use super::ComputeApi;
use super::create::{default_engine, idle_timeout};
use crate::claims::ComputeKey;
use crate::settings::Profile;
use crate::start::{self, AskedStart, Outside};

/// The setup compute's name (a person's create answers `KRISHIV_COMPUTE_NAME_RESERVED`).
pub const SETUP_COMPUTE: &str = "default";

/// The setup compute's size when the install offers it.
const SETUP_SIZE: &str = "XS";

/// The backend only a server's URL makes; setup has none to give.
const REGISTERED: &str = "registered";

/// What [`ComputeApi::make_default`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupCompute {
    /// The compute `default`, its id; asked to start.
    Made(Uuid),
    /// None: the install offers no backend the platform starts, or no available size.
    NotOffered,
}

impl ComputeApi {
    /// Makes the compute `default` of `workspace_id` in setup's transaction `tx` (scoped to that workspace), owned
    /// by `owner`, names it the workspace's MCP compute and asks its start (see the module doc). Writes nothing
    /// when the install offers no backend or size for it.
    ///
    /// # Errors
    /// The database, or a start the gate refuses (a new organization holds no cause, so that is a fault): the
    /// caller drops `tx`, and setup fails as a whole.
    pub async fn make_default(
        &self,
        tx: &mut TenantTx,
        org_id: Uuid,
        workspace_id: Uuid,
        owner: Uuid,
    ) -> Result<SetupCompute, ApiError> {
        let rules = &self.rules;
        let Some(backend) = rules.backends.iter().find(|b| *b != REGISTERED) else {
            return Ok(SetupCompute::NotOffered);
        };
        let size = match rules.sizes.for_new(SETUP_SIZE) {
            Ok(size) => size,
            Err(_) => match rules.sizes.all().iter().find(|s| s.available) {
                Some(size) => size,
                None => return Ok(SetupCompute::NotOffered),
            },
        };
        let profile = Profile::Sql;
        let idle = idle_timeout(rules, profile, None).map_err(|e| e.0)?;
        let engine = default_engine(tx, rules).await.map_err(|e| e.0)?;
        let id = Uuid::now_v7();
        let label = (rules.label)();
        sqlx::query!(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                                   backend, engine_setting, spark_version, idle_timeout, owner_principal, \
                                   created_by, mode) \
             VALUES ($1, $2, $3, $4, $5, $6, 'shared', $7, $8, $9, $10, $11, $12, $13, $13, 'auto')",
            org_id,
            workspace_id,
            id,
            SETUP_COMPUTE,
            self.access.name_key(SETUP_COMPUTE),
            label,
            size.name,
            profile.as_str(),
            backend,
            engine,
            rules.spark_version,
            idle,
            owner,
        )
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
        sqlx::query!(
            "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
            org_id,
            workspace_id,
            id,
        )
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
        sqlx::query!(
            "INSERT INTO workspace_agent_settings (org_id, workspace_id, default_mcp_compute_id) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (org_id, workspace_id) DO UPDATE \
                 SET default_mcp_compute_id = EXCLUDED.default_mcp_compute_id, \
                     version = workspace_agent_settings.version + 1, set_at = now()",
            org_id,
            workspace_id,
            id,
        )
        .execute(&mut **tx)
        .await
        .map_err(failed)?;
        // The organization was made in this transaction: no plan, cap or quota holds, it has no certificate row
        // yet, and setup makes an ordinary organization, never the operations one.
        let outside = Outside {
            plan: false,
            spending_cap: false,
            quota: false,
            org_certificate_issued: true,
            in_operations_workspace: false,
        };
        let key = ComputeKey {
            org_id,
            workspace_id,
            compute_id: id,
        };
        start::start_in(tx, &key, AskedStart::Start, &outside, &self.rules.admission)
            .await
            .map_err(|e| failed(super::during("the setup compute's start: ", &e)))?;
        let compute = ComputeId::from_uuid(id).to_string();
        let details = [("actor", "system"), ("reason", "setup")];
        let mut record = AuditRecord::new(
            Uuid::now_v7(),
            RecordTable::Workspace,
            "compute.create",
            Outcome::Allowed,
        );
        record.object = Some(Object {
            kind: "compute",
            id: Some(&compute),
            name: Some(SETUP_COMPUTE),
        });
        record.compute_id = Some(&compute);
        record.details = &details;
        audit::write_record(tx, &record).await.map_err(failed)?;
        Ok(SetupCompute::Made(id))
    }
}

fn failed(e: impl super::Failure) -> ApiError {
    super::internal(e).0
}
