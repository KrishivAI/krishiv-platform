// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The managed storage root at start: the Iceberg commits and the sample bundle over it, and its part of the
//! system health.

use std::sync::Arc;

use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::samples::bundle::DirBundle;
use krishiv_platform_catalog::samples::install::SampleData;
use krishiv_platform_store::Store;

use super::{SAMPLES_DIR, ServeConfig, ServeError, log};
use crate::managed::{ManagedCommits, STORAGE_ROOT};
use crate::mounts;
use crate::system_health::{KeptRoot, StoragePart};

/// What [`super::start_parts`] takes from the storage root.
pub(super) struct ManagedStorage {
    pub(super) commits: Arc<dyn Commits>,
    pub(super) bundle: Arc<dyn SampleData>,
    pub(super) health: StorageHealth,
}

/// What the system health looks at in the storage root.
pub(super) struct StorageHealth {
    /// The root's folder as it was at the start; `None` without a root and for one in the object store.
    pub(super) kept_root: Option<KeptRoot>,
    pub(super) part: StoragePart,
}

impl ManagedStorage {
    /// Opens the configured root; without one, commits are refused and there are no samples.
    pub(super) fn open(config: &ServeConfig, store: &Store) -> Result<Self, ServeError> {
        let mut kept_root = None;
        let mut storage_part = StoragePart::new(None);
        let (commits, bundle): (Arc<dyn Commits>, Arc<dyn SampleData>) = match (
            &config.storage_root,
            &config.samples_dir,
        ) {
            (Some(root), samples_dir) => {
                root.prepare()
                    .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
                log("storage", &format!("managed root {root:?}"));
                let commits = ManagedCommits::open(
                    root,
                    config.object_store.as_ref(),
                    &config.console_url,
                    store,
                )?;
                if let Some(folder) = root.folder() {
                    // The system health's storage part checks later that the root is still this folder.
                    let kept = KeptRoot::at_start(folder)
                        .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
                    storage_part = StoragePart::new(Some(kept.clone()));
                    kept_root = Some(kept);
                } else {
                    storage_part = StoragePart::in_bucket(commits.clone());
                    log(
                        "storage",
                        "the root is in the object store: computes started by this install get no catalog yet",
                    );
                }
                let bundle: Arc<dyn SampleData> = match samples_dir {
                    Some(dir) => {
                        let bundle = DirBundle::open(dir, Arc::new(commits.writes()))
                            .map_err(|e| ServeError::Config(format!("{SAMPLES_DIR}: {e}")))?;
                        log("samples", &format!("bundle {}", dir.display()));
                        Arc::new(bundle)
                    }
                    None => {
                        log("samples", &format!("no bundle ({SAMPLES_DIR} unset)"));
                        Arc::new(mounts::NoBundle)
                    }
                };
                (Arc::new(commits), bundle)
            }
            (None, Some(_)) => {
                return Err(ServeError::Config(format!(
                    "{SAMPLES_DIR} is set without {STORAGE_ROOT}: the samples need managed storage"
                )));
            }
            (None, None) => {
                log(
                    "storage",
                    &format!("no managed root ({STORAGE_ROOT} unset): Iceberg commits are refused"),
                );
                (Arc::new(mounts::NoCommits), Arc::new(mounts::NoBundle))
            }
        };
        Ok(Self {
            commits,
            bundle,
            health: StorageHealth {
                kept_root,
                part: storage_part,
            },
        })
    }
}
