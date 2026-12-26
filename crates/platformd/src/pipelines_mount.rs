// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the pipeline routes ask of the installation: the folder a workspace's own pipelines keep their state in, and
//! the loop that sweeps their deploys.

use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::Caller;
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_pipelines::seams::{SeamFuture, Storage};
use krishiv_platform_pipelines::storage::StorageUri;
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

use crate::log_text::log_error;
use crate::managed::StorageRoot;
use crate::serve::log;

/// How long the sweep waits between two looks.
const SWEEP_EVERY: Duration = Duration::from_mins(1);

/// How long a deploy may stand still before the sweep takes it up. One that runs holds its lock, whatever its age.
const DEPLOY_IDLE: Duration = Duration::from_mins(2);

/// Sweeps the pipelines' deploys until `stop`.
pub(crate) async fn sweep_deploys(pipelines: Pipelines, stop: impl Future<Output = ()> + Send) {
    tokio::pin!(stop);
    let work = async {
        loop {
            match pipelines.sweep(DEPLOY_IDLE).await {
                Ok(swept) => {
                    if swept.finished > 0 || swept.diverged > 0 {
                        log(
                            "pipeline_deploys_swept",
                            &format!("finished {}, diverged {}", swept.finished, swept.diverged),
                        );
                    }
                    for (pipeline, why) in &swept.skipped {
                        log("pipeline_deploy_not_settled", &format!("{pipeline}: {why}"));
                    }
                }
                Err(e) => log_error("pipeline_deploy_sweep_failed", None, &e),
            }
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    };
    tokio::select! {
        () = &mut stop => {}
        () = work => {}
    }
}

/// The pipeline routes' state over this process's modules.
pub(crate) fn pipelines(store: &Store, root: Option<&StorageRoot>) -> Pipelines {
    Pipelines::new(
        store.clone(),
        Arc::new(RoleCheck::new(store.clone())),
        Arc::new(ManagedFolders(root.map(|root| root.url().to_owned()))),
    )
}

/// The installation's managed storage, by the address of its root; it ends in `/`.
struct ManagedFolders(Option<String>);

impl Storage for ManagedFolders {
    fn managed(&self, org: Uuid, workspace: Uuid) -> Result<Option<StorageUri>, ApiError> {
        self.0
            .as_ref()
            .map(|root| StorageUri::parse(&format!("{root}o/{org}/w/{workspace}/_pipelines")))
            .transpose()
            .map_err(|problem| {
                ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
                    .with_cause(Cause::new("the managed storage root ").cause(&problem.0.into()))
            })
    }

    /// Nobody may: the installation has no external locations yet.
    fn may_keep<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _workspace: Uuid,
        _folder: &'a StorageUri,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: Uuid = Uuid::from_u128(1);
    const WORKSPACE: Uuid = Uuid::from_u128(2);

    fn managed(root: Option<&str>) -> Result<Option<String>, ApiError> {
        Ok(ManagedFolders(root.map(str::to_owned))
            .managed(ORG, WORKSPACE)?
            .map(|folder| folder.as_str().to_owned()))
    }

    #[test]
    fn a_workspace_keeps_its_pipelines_under_its_own_folder() -> Result<(), String> {
        for root in ["s3://lake/prod/", "file:///var/lib/krishiv/lake/"] {
            let root = StorageRoot::parse(root)?;
            assert_eq!(
                managed(Some(root.url())).map_err(|e| e.message().to_owned())?,
                Some(format!("{}o/{ORG}/w/{WORKSPACE}/_pipelines", root.url()))
            );
        }
        Ok(())
    }

    #[test]
    fn an_installation_without_managed_storage_has_no_folder() {
        assert!(matches!(managed(None), Ok(None)));
    }

    #[test]
    fn a_root_that_is_no_folder_is_our_error_and_is_not_repeated() -> Result<(), &'static str> {
        let refused = managed(Some("gs://secret-lake/"))
            .err()
            .ok_or("a root of an unknown kind")?;
        assert_eq!(refused.message(), "Something went wrong on our side.");
        Ok(())
    }
}
