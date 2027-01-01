// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One start: choose a backend, make the sandbox, give it its identity.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::{SandboxProblem, SandboxState, StopReason};
use krishiv_platform_sandbox_backend::{
    Candidate, Image, ImageKind, Need, SandboxError, SandboxRef, choose,
};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;
use krishiv_sandbox_protocol::{Credential, IdentityFile, PutIdentity, Sensitive};
use tokio::time::Instant;

use super::{Inner, Work, after};
use crate::backend::within;
use crate::cause;
use crate::due::START_LIMIT;
use crate::row::{FAILED, HOST_UNREACHABLE, LIMIT, NO_BACKEND, Row, TIMEOUT, problem};
use crate::seams::{AgentError, IdentityError, IdentityFiles};
use crate::state::Event;
use crate::store::{self, Admitted, Claim, Fenced};

/// How long a backend may take to say what it can do.
pub(super) const CAPS_LIMIT: Duration = Duration::from_secs(5);
/// The pause between two tries of a start's step.
const RETRY: Duration = Duration::from_millis(200);
/// When the loop looks at a sandbox again that is well.
pub(super) const LOOK_EVERY: Duration = Duration::from_secs(10);

/// Why a sandbox that was made did not get its identity.
enum NoIdentity {
    /// The owner has no access any more.
    Refused,
    /// The start failed.
    Failed(SandboxProblem),
}

impl Inner {
    /// Starts the sandbox of `claim`. Every failure of the sandbox ends in its row.
    ///
    /// # Errors
    /// The database's. The claim then lapses, and the loop records a failed start.
    pub(super) async fn start(&self, claim: &Claim, mut work: Work) -> Result<(), StoreError> {
        let Some((chosen, isolation)) = self.choose(claim, &mut work).await? else {
            return Ok(());
        };
        let backend = &self.parts.backends[chosen];

        let Some(mut fenced) = self.fence(claim).await? else {
            return Ok(());
        };
        if fenced.row().state != SandboxState::Requested {
            return self.release(fenced).await;
        }
        let hash = work.spec.hash();
        let over = match fenced
            .admit(&work.settings.limits, backend.kind(), hash.as_str())
            .await?
        {
            Admitted::Yes => None,
            Admitted::OwnerFull => Some((
                "you have as many running sessions as the workspace allows one person",
                work.settings.limits.owner,
            )),
            Admitted::WorkspaceFull => Some((
                "the workspace has as many running sessions as it allows",
                work.settings.limits.workspace,
            )),
        };
        if let Some((text, limit)) = over {
            fenced
                .problem(&problem(LIMIT, &format!("{text} ({limit})")))
                .await?;
            fenced.take(Event::Refused).await?;
            return self.release(fenced).await;
        }
        fenced.commit().await?;

        let made = self.create(chosen, &work).await;
        let Some(mut fenced) = self.fence(claim).await? else {
            // Another manager has the row. If it ended the sandbox before this one was made, the sweep finds it.
            return Ok(());
        };
        let sandbox = match made {
            Ok(sandbox) => sandbox,
            Err(error) => {
                tracing::warn!(sandbox_id = %claim.key.id, backend = backend.kind(), cause = %cause::of_backend(&error), "no sandbox was made");
                return self.fail(fenced, &create_problem(&error)).await;
            }
        };
        // Recorded also when the owner has stopped it meanwhile: the loop needs it to destroy the sandbox.
        fenced
            .made(&sandbox, isolation, self.parts.control_key_id)
            .await?;
        if fenced.row().state != SandboxState::Requested {
            return self.release(fenced).await;
        }
        fenced.take(Event::Accepted).await?;
        // The files are built from this row: a renewal is recorded with what it says, not with a later change.
        let built_from = fenced.commit().await?;

        let epoch = self.renewals.epoch();
        let given = self.give_identity(&built_from, &sandbox, &work).await;
        let Some(mut fenced) = self.fence(claim).await? else {
            return Ok(());
        };
        if fenced.row().state != SandboxState::Starting {
            return self.release(fenced).await;
        }
        match given {
            Ok(renew_at) => {
                fenced.take(Event::Ready).await?;
                fenced.open_interval().await?;
                let look_at = after(self.now(), LOOK_EVERY);
                let row = fenced.finish(look_at).await?;
                self.count_start(&row);
                self.renewals.put(&built_from, renew_at, epoch);
                Ok(())
            }
            Err(NoIdentity::Refused) => {
                fenced.take(Event::Stop(StopReason::Admin)).await?;
                self.release(fenced).await
            }
            Err(NoIdentity::Failed(problem)) => self.fail(fenced, &problem).await,
        }
    }

    pub(super) async fn fence(&self, claim: &Claim) -> Result<Option<Fenced>, StoreError> {
        store::fence(&self.parts.store, claim, self.now()).await
    }

    /// Writes `fenced` and leaves the sandbox to the loop, at once.
    pub(super) async fn release(&self, fenced: Fenced) -> Result<(), StoreError> {
        fenced.finish(self.now()).await.map(drop)
    }

    /// Records a failed start, unless the sandbox is ending anyway.
    async fn fail(&self, mut fenced: Fenced, why: &SandboxProblem) -> Result<(), StoreError> {
        if matches!(
            fenced.row().state,
            SandboxState::Requested | SandboxState::Starting
        ) {
            fenced.problem(why).await?;
            fenced.take(Event::StartFailed).await?;
        }
        self.release(fenced).await
    }

    /// The index of the backend for `work`, and how it separates. Sets the image. Without a backend the row says
    /// so, and the answer is `None`.
    async fn choose(
        &self,
        claim: &Claim,
        work: &mut Work,
    ) -> Result<Option<(usize, &'static str)>, StoreError> {
        let mut answers = Vec::new();
        for (index, backend) in self.parts.backends.iter().enumerate() {
            match tokio::time::timeout(CAPS_LIMIT, backend.capabilities()).await {
                Ok(caps) => answers.push((index, backend.kind(), caps)),
                Err(_) => {
                    tracing::warn!(
                        backend = backend.kind(),
                        "a sandbox backend does not answer"
                    );
                }
            }
        }
        let candidates: Vec<Candidate<'_>> = answers
            .iter()
            .map(|(_, kind, caps)| Candidate { kind, caps })
            .collect();
        let spec = &mut work.spec;
        let lifetime = self.now().duration_until(spec.hard_limit_at);
        let need = Need {
            profile: spec.profile,
            image: work.image.as_ref().map(Image::kind),
            egress: &spec.egress,
            lifetime: Duration::try_from(lifetime).unwrap_or_default(),
            manager_files: spec.manager_files,
        };
        let policy = self.parts.config.policy.raised(work.settings.min_isolation);
        let why = match choose(&policy, &need, &candidates) {
            Ok(chosen) => {
                let (index, _, caps) = &answers[chosen];
                let own = match caps.image {
                    Some(ImageKind::Pinned) => self.parts.config.default_image.clone(),
                    Some(ImageKind::Host) | None => Some(Image::Host),
                };
                if let Some(image) = work.image.take().or(own) {
                    spec.image = image;
                    return Ok(Some((*index, caps.isolation.as_str())));
                }
                problem(
                    FAILED,
                    "the workspace and the install have set no image for sandboxes",
                )
            }
            Err(none) => problem(NO_BACKEND, &none.to_string()),
        };
        if let Some(mut fenced) = self.fence(claim).await? {
            if fenced.row().state == SandboxState::Requested {
                fenced.problem(&why).await?;
                fenced.take(Event::Refused).await?;
            }
            self.release(fenced).await?;
        }
        Ok(None)
    }

    /// Makes the sandbox, trying again while that can help. The backend knows a repeated request by its id.
    async fn create(&self, chosen: usize, work: &Work) -> Result<SandboxRef, SandboxError> {
        let end = Instant::now() + START_LIMIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match within(left, self.parts.backends[chosen].create(&work.spec)).await {
                Err(error) if error.is_retryable() && Instant::now() + RETRY < end => {
                    tokio::time::sleep(RETRY).await;
                }
                answer => return answer,
            }
        }
    }

    /// Gives the sandbox its files and its hard limit, which lets its code start. Answers when the files are to be
    /// renewed.
    async fn give_identity(
        &self,
        row: &Row,
        sandbox: &SandboxRef,
        work: &Work,
    ) -> Result<Timestamp, NoIdentity> {
        let mut last = Cause::new("agent: no answer");
        let tries = async {
            let mut bootstrap = true;
            let mut sent = 0;
            loop {
                let tried = self.try_identity(row, sandbox, work, bootstrap, &mut sent);
                match tried.await {
                    Ok(renew_at) => return Ok(renew_at),
                    Err(TryError::Refused) => return Err(NoIdentity::Refused),
                    // The agent took the bootstrap credential before, and its answer was lost: it knows the control
                    // credential now.
                    Err(TryError::Agent(AgentError::NotAllowed)) => {
                        last = cause::of_agent(&AgentError::NotAllowed);
                        bootstrap = !bootstrap;
                    }
                    Err(TryError::Agent(error)) => last = cause::of_agent(&error),
                    Err(TryError::Identity(error)) => last = cause::of_identity(&error),
                }
                tokio::time::sleep(RETRY).await;
            }
        };
        match tokio::time::timeout(START_LIMIT, tries).await {
            Ok(answer) => answer,
            Err(_) => {
                tracing::warn!(sandbox_id = %row.key.id, cause = %last, "a sandbox was not ready in time");
                Err(NoIdentity::Failed(problem(
                    TIMEOUT,
                    &format!(
                        "the sandbox was not ready within {} s",
                        START_LIMIT.as_secs()
                    ),
                )))
            }
        }
    }

    async fn try_identity(
        &self,
        row: &Row,
        sandbox: &SandboxRef,
        work: &Work,
        bootstrap: bool,
        sent: &mut usize,
    ) -> Result<Timestamp, TryError> {
        let control = self.parts.control_key.credential(row.key.id);
        let credential = if bootstrap {
            Credential::Bootstrap {
                bootstrap: Sensitive::new(work.spec.bootstrap.expose().to_owned()),
                control,
            }
        } else {
            Credential::Control(control)
        };
        let mut agent = self
            .parts
            .agents
            .connect(&sandbox.channel, row.key.id, credential)
            .await
            .map_err(TryError::Agent)?;
        // The owner can have lost the access while the sandbox was made. Then the files do not go in either.
        if work.files.len() > *sent {
            let checked = self.parts.identities.check(row).await;
            checked.map_err(TryError::identity)?;
        }
        // Before the identity files, which let the code start.
        self.put_files(row, sandbox, work, sent)
            .await
            .map_err(TryError::Agent)?;
        // After the connection, so that the files are fresh and the owner's access is checked as late as can be.
        let files = self.identity(row).await.map_err(TryError::identity)?;
        let renew_at = files.renew_at;
        let mut put = put_identity(files);
        put.files.extend(work.secret_files.iter().cloned());
        // The limit first: the files let the code start.
        agent
            .set_deadline(row.hard_limit_at)
            .await
            .map_err(TryError::Agent)?;
        agent.put_identity(put).await.map_err(TryError::Agent)?;
        Ok(renew_at)
    }
}

enum TryError {
    Refused,
    Agent(AgentError),
    Identity(IdentityError),
}

impl TryError {
    fn identity(error: IdentityError) -> Self {
        match error {
            IdentityError::Refused => Self::Refused,
            error => Self::Identity(error),
        }
    }
}

/// The message that writes `files`.
pub(super) fn put_identity(files: IdentityFiles) -> PutIdentity {
    PutIdentity {
        files: files
            .files
            .into_iter()
            .map(|(name, content)| IdentityFile { name, content })
            .collect(),
        remove: files.remove,
    }
}

/// What the owner reads. The backend's own words can name hosts and paths of the install: they are for the log. Only
/// the closed port is told in the backend's words: it occurs on a single-person install, whose one person has to run
/// the command in it.
fn create_problem(error: &SandboxError) -> SandboxProblem {
    match error {
        SandboxError::LimitReached { .. } => problem(
            LIMIT,
            "the install has as many sandboxes as its backend allows",
        ),
        SandboxError::Unavailable { .. } => problem(
            TIMEOUT,
            "the sandbox backend did not make the sandbox in time",
        ),
        SandboxError::HostUnreachable { reason } => problem(HOST_UNREACHABLE, reason),
        _ => problem(FAILED, "the sandbox backend could not make the sandbox"),
    }
}
