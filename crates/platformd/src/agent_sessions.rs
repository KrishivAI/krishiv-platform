// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Ends the engine sessions of suspended agents ([`EndSessions`]) over each member's admin service, as the install's
//! program certificate.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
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
    /// Whose program certificate the members take.
    authority: Arc<InstallAuthority>,
    metrics: Arc<Metrics>,
    /// Per member, the page token its next sweep starts from: a sweep cut off by `MEMBER_TIMEOUT` leaves the next one
    /// the pages it did not reach.
    resume: Mutex<HashMap<Uuid, String>>,
}

impl MemberSessions {
    /// Over `authority`'s program certificate, counting in `metrics`.
    #[must_use]
    pub fn new(authority: Arc<InstallAuthority>, metrics: Arc<Metrics>) -> Self {
        Self {
            authority,
            metrics,
            resume: Mutex::default(),
        }
    }

    async fn end_on(
        &self,
        member: &EngineMember,
        agents: &HashSet<String>,
        resume: &Mutex<String>,
    ) -> Result<(), String> {
        let certificate = self
            .authority
            .statements_certificate()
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
        let client = AdminClient::connect_lazy(&address, Some(&tls)).map_err(|e| e.to_string())?;
        end_sessions(&client, agents, &self.metrics, resume).await
    }

    /// The page token `member`'s next sweep starts from; empty for the first page.
    fn resume_of(&self, member: Uuid) -> String {
        let resume = self.resume.lock().unwrap_or_else(PoisonError::into_inner);
        resume.get(&member).cloned().unwrap_or_default()
    }

    /// Keeps `token` for `member`'s next sweep; an empty one, the first page, is not kept.
    fn keep(&self, member: Uuid, token: String) {
        let mut resume = self.resume.lock().unwrap_or_else(PoisonError::into_inner);
        if token.is_empty() {
            resume.remove(&member);
        } else {
            resume.insert(member, token);
        }
    }
}

/// The longest one `KillSession` is waited for, so that one stalled kill leaves the member's other sessions their turn.
const KILL_TIMEOUT: Duration = Duration::from_secs(1);

/// Ends every open session that runs as, or for, one of `agents`, page by page from the token in `resume` to the end
/// of the list, each page's matches before the next page is asked for, so that kills start however long the whole list
/// is. `resume` holds the next page's token as soon as a page is read, and the first page's (empty) once the last one
/// is: a call cut off by its caller's timeout, by stalled kills on one page, leaves the next call the pages after it,
/// and the list is gone through again from its start after the end. Each ended one is counted as it ends. One that
/// cannot be ended, or does not answer within `KILL_TIMEOUT`, does not keep the others; the last such failure is the
/// answer. A page's matches are taken from a different start each time, so a session that stalls its kill is not always
/// the one that comes first.
///
/// # Errors
/// The sessions could not be listed (`resume` is then the first page's, as the token may be one the engine no longer
/// takes), or one could not be ended.
pub async fn end_sessions(
    client: &AdminClient,
    agents: &HashSet<String>,
    metrics: &Metrics,
    resume: &Mutex<String>,
) -> Result<(), String> {
    let mut failed = None;
    let mut page_token = resume
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    loop {
        let listed = client.open_sessions_page(&page_token).await;
        let (page, next) = listed.map_err(|e| {
            resume
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            e.to_string()
        })?;
        next.clone_into(&mut resume.lock().unwrap_or_else(PoisonError::into_inner));
        let mut matching: Vec<_> = page
            .into_iter()
            .filter(|s| agents.contains(&s.principal) || agents.contains(&s.delegated_by))
            .collect();
        if !matching.is_empty() {
            let start = usize::try_from(Uuid::new_v4().as_u128() % matching.len() as u128)
                .unwrap_or_default();
            matching.rotate_left(start);
        }
        for session in matching {
            let request = Uuid::new_v4().to_string();
            let kill = client.kill_session(&session.session_id, &request);
            match tokio::time::timeout(KILL_TIMEOUT, kill).await {
                Ok(Ok(true)) => metrics.agent_sessions_ended(1),
                // It ended by itself.
                Ok(Ok(false)) => {}
                Ok(Err(error)) => failed = Some(error.to_string()),
                Err(_) => failed = Some(format!("no answer to the end of {}", session.session_id)),
            }
        }
        if next.is_empty() {
            return failed.map_or(Ok(()), Err);
        }
        page_token = next;
    }
}

impl EndSessions for MemberSessions {
    fn end<'a>(
        &'a self,
        member: &'a EngineMember,
        agents: &'a HashSet<String>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // Kept as each page is read, so a sweep cut off by the timeout still leaves the next one where it got to.
            let resume = Mutex::new(self.resume_of(member.id));
            let outcome =
                tokio::time::timeout(MEMBER_TIMEOUT, self.end_on(member, agents, &resume))
                    .await
                    .unwrap_or_else(|_| Err("no answer in time".to_owned()));
            self.keep(
                member.id,
                resume.into_inner().unwrap_or_else(PoisonError::into_inner),
            );
            if let Err(error) = outcome {
                log(
                    "agent_sessions_not_ended",
                    &format!("member {}: {error}", member.id),
                );
            }
        })
    }
}
