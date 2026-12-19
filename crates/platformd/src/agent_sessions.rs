// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Ends the engine sessions of suspended agents ([`EndSessions`]) over each member's admin service, as the install's
//! program certificate.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_computes::backend::{BackendRef, MemberId};
use krishiv_platform_engine_client::AdminClient;
use krishiv_platform_identity::agent_sweep::{EndSessions, EngineMember};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_telemetry::metrics::Metrics;
use serde_json::Value;
use uuid::Uuid;

use crate::compute_specs::{admin_address, program_tls};
use crate::install_authority::InstallAuthority;
use crate::serve::log;

/// The longest one member is asked. A statement's cancel does not wait for its tasks, so a healthy member needs far less.
const MEMBER_TIMEOUT: Duration = Duration::from_secs(5);

/// Ends sessions through the members' admin services.
#[derive(Debug)]
pub struct MemberSessions {
    /// Whose program certificate the members take; without one this process runs no members.
    authority: Option<Arc<InstallAuthority>>,
    metrics: Arc<Metrics>,
}

impl MemberSessions {
    /// Over `authority`'s program certificate, counting in `metrics`.
    #[must_use]
    pub fn new(authority: Option<Arc<InstallAuthority>>, metrics: Arc<Metrics>) -> Self {
        Self { authority, metrics }
    }

    async fn end_on(
        &self,
        authority: &InstallAuthority,
        member: &EngineMember,
        agents: &HashSet<String>,
    ) -> Result<(), String> {
        let certificate = authority
            .program_certificate()
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no program certificate")?;
        let backend_ref = member
            .backend_ref
            .as_ref()
            .and_then(Value::as_object)
            .map(|fields| BackendRef::from_object(fields.clone()));
        let address = admin_address(member.address.as_deref(), backend_ref.as_ref())
            .map_err(|e| e.to_string())?;
        let tls = program_tls(&certificate, MemberId(member.id)).map_err(|e| e.to_string())?;
        let client = AdminClient::connect_lazy(&address.to_string(), Some(&tls))
            .map_err(|e| e.to_string())?;
        end_sessions(&client, agents, &self.metrics).await
    }
}

/// Ends every open session that runs as, or for, one of `agents`. Each ended one is counted as it ends, and one that
/// cannot be ended does not keep the others; the last such failure is the answer.
///
/// # Errors
/// The sessions could not be listed, or one could not be ended.
pub async fn end_sessions(
    client: &AdminClient,
    agents: &HashSet<String>,
    metrics: &Metrics,
) -> Result<(), String> {
    let mut failed = None;
    for session in client.open_sessions().await.map_err(|e| e.to_string())? {
        if !agents.contains(&session.principal) && !agents.contains(&session.delegated_by) {
            continue;
        }
        match client
            .kill_session(&session.session_id, &Uuid::new_v4().to_string())
            .await
        {
            Ok(true) => metrics.agent_sessions_ended(1),
            // It ended by itself.
            Ok(false) => {}
            Err(error) => failed = Some(error.to_string()),
        }
    }
    failed.map_or(Ok(()), Err)
}

impl EndSessions for MemberSessions {
    fn end<'a>(
        &'a self,
        member: &'a EngineMember,
        agents: &'a HashSet<String>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(authority) = &self.authority else {
                return;
            };
            let outcome =
                tokio::time::timeout(MEMBER_TIMEOUT, self.end_on(authority, member, agents))
                    .await
                    .unwrap_or_else(|_| Err("no answer in time".to_owned()));
            if let Err(error) = outcome {
                log(
                    "agent_sessions_not_ended",
                    &format!("member {}: {error}", member.id),
                );
            }
        })
    }
}
