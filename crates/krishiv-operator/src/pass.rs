// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One pass of one object over a [`Cluster`]: the reads [`crate::reconcile`] needs, then its writes in the order
//! its rules require. The Pod is created only after the status that sets `PodCreated` was written, and only in
//! the pass that wrote it; a status write that fails ends the pass before any create.

use std::collections::HashSet;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use krishiv_platform_compute_kubernetes::crd::{KrishivCompute, Phase, condition};
use kube::api::DynamicObject;

use crate::admit::{self, Decision};
use crate::cluster::{ApiError, Cluster};
use crate::config::OperatorConfig;
use crate::pod;
use crate::reconcile::{self, Action, CreateOutcome, PodFacts, PodView, Step};
use crate::settings::Settings;

/// How often the answer of a create is written again after another write moved the object.
const OUTCOME_WRITES: u32 = 3;

/// When the object wants its next pass, with no event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// At the next event or resync.
    Later,
    /// After a short wait.
    Soon,
}

/// Why a pass ended early. The loop logs it and passes the object again.
#[derive(Debug, thiserror::Error)]
pub enum PassError {
    /// The object does not decode as a `KrishivCompute`. It is reported alone: the other objects go on.
    #[error("not a KrishivCompute: {0}")]
    Decode(#[from] serde_json::Error),
    /// An API call failed.
    #[error(transparent)]
    Api(#[from] ApiError),
    /// The member's Service name is taken by an object that is not this one's.
    #[error("a Service of this object's name has another owner")]
    ServiceNameTaken,
}

/// Runs one pass of `object` at `now`. `looked` holds the uids whose settings ConfigMap was already missing once.
///
/// # Errors
/// [`PassError`]; the object's state is left for the next pass to read.
pub async fn run<C: Cluster>(
    cluster: &C,
    object: &DynamicObject,
    config: &OperatorConfig,
    looked: &mut HashSet<String>,
    now: &Time,
) -> Result<Next, PassError> {
    let obj = decode(object)?;
    if admit::decide(&obj, config) == Decision::NotMine {
        return Ok(Next::Later);
    }
    let Some(name) = obj.metadata.name.clone() else {
        return Ok(Next::Later);
    };
    let uid = obj.metadata.uid.clone().unwrap_or_default();
    let view = view(cluster, &name).await?;
    let settings = if starts(&obj) {
        match cluster.settings(&obj.spec.engine_config_ref).await {
            Settings::Missing { .. } => Settings::Missing {
                again: looked.contains(&uid),
            },
            other => other,
        }
    } else {
        // Not read: `next` looks at the settings only on a pass that may create the Pod.
        Settings::Unreadable("not read".to_owned())
    };
    let Step { status, action } = reconcile::next(&obj, &view, &settings, config, now);
    if action != Action::LookAgain {
        looked.remove(&uid);
    }
    if let Action::MarkPodCreated { conf } = &action {
        // `next` built the same Pod from the same input, so this build succeeds.
        let Ok(member) = pod::build(&obj, config, conf) else {
            return Ok(Next::Soon);
        };
        // The Service first: it is harmless without a Pod, and a failure here costs nothing.
        service(cluster, &obj, &member.service).await?;
        let Some(status) = status else {
            return Ok(Next::Soon);
        };
        let written = cluster.write_status(&obj, &status).await?;
        let outcome = create(cluster, &name, &member.pod).await?;
        return finish(cluster, written, &name, &outcome, config, now).await;
    }
    if let Some(status) = &status {
        cluster.write_status(&obj, status).await?;
    }
    match action {
        Action::LookAgain => {
            looked.insert(uid);
            Ok(Next::Soon)
        }
        Action::DeletePod { grace_seconds } => {
            cluster.delete_pod(&name, grace_seconds).await?;
            Ok(Next::Later)
        }
        Action::None | Action::MarkPodCreated { .. } => Ok(Next::Later),
    }
}

/// Decodes one listed object.
///
/// # Errors
/// The object does not have the CRD's shape.
pub fn decode(object: &DynamicObject) -> Result<KrishivCompute, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(object)?)
}

/// Whether a pass of `obj` may create its Pod.
fn starts(obj: &KrishivCompute) -> bool {
    let Some(status) = &obj.status else {
        return true;
    };
    let ended = matches!(
        status.phase.as_deref().map(Phase::parse),
        Some(Phase::Exited | Phase::Refused)
    );
    let created = status
        .conditions
        .iter()
        .any(|c| c.type_ == condition::POD_CREATED && c.status == "True");
    !ended && !created
}

async fn view<C: Cluster>(cluster: &C, name: &str) -> Result<PodView, ApiError> {
    Ok(cluster
        .pod(name)
        .await?
        .map_or(PodView::Absent, |p| PodView::Present(PodFacts::of(&p))))
}

async fn service<C: Cluster>(
    cluster: &C,
    obj: &KrishivCompute,
    service: &k8s_openapi::api::core::v1::Service,
) -> Result<(), PassError> {
    match cluster.create_service(service).await {
        Ok(()) => Ok(()),
        Err(e) if e.code() == Some(409) => {
            let name = service.metadata.name.as_deref().unwrap_or_default();
            let ours = cluster.service(name).await?.is_some_and(|s| {
                s.metadata.owner_references.iter().flatten().any(|o| {
                    o.controller == Some(true) && Some(&o.uid) == obj.metadata.uid.as_ref()
                })
            });
            if ours {
                Ok(())
            } else {
                Err(PassError::ServiceNameTaken)
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Creates the Pod once and classes the answer. The create is never retried.
async fn create<C: Cluster>(
    cluster: &C,
    name: &str,
    pod: &k8s_openapi::api::core::v1::Pod,
) -> Result<CreateOutcome, ApiError> {
    let error = match cluster.create_pod(pod).await {
        Ok(created) => return Ok(CreateOutcome::Created(PodFacts::of(&created))),
        Err(e) => e,
    };
    Ok(match error {
        ApiError::Status { code: 409, .. } => {
            CreateOutcome::AlreadyExists(view(cluster, name).await?)
        }
        // A ResourceQuota's refusal says so; any other 403 does not wake again.
        ApiError::Status { code: 403, message } if message.contains("exceeded quota") => {
            CreateOutcome::QuotaExceeded(message)
        }
        ApiError::Status {
            code: 400 | 403 | 422,
            message,
        } => CreateOutcome::Rejected(message),
        ApiError::Status { .. } | ApiError::Lost(_) => {
            CreateOutcome::Unknown(view(cluster, name).await?)
        }
    })
}

/// Writes what the create answered. A conflict (another write moved the object) reads it again.
async fn finish<C: Cluster>(
    cluster: &C,
    mut written: KrishivCompute,
    name: &str,
    outcome: &CreateOutcome,
    config: &OperatorConfig,
    now: &Time,
) -> Result<Next, PassError> {
    for attempt in 1..=OUTCOME_WRITES {
        let Step { status, action } = reconcile::after_create(&written, outcome, config, now);
        if let Some(status) = &status
            && let Err(e) = cluster.write_status(&written, status).await
        {
            if e.code() != Some(409) || attempt == OUTCOME_WRITES {
                return Err(e.into());
            }
            let Some(fresh) = cluster.object(name).await? else {
                return Ok(Next::Later);
            };
            let fresh = decode(&fresh)?;
            if fresh.metadata.uid != written.metadata.uid {
                return Ok(Next::Soon);
            }
            written = fresh;
            continue;
        }
        if let Action::DeletePod { grace_seconds } = action {
            cluster.delete_pod(name, grace_seconds).await?;
        }
        break;
    }
    Ok(Next::Later)
}

#[cfg(test)]
mod tests;
