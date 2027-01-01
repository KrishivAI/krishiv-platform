// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether the engine can limit the size of a sandbox's own folder. It can when its volumes are on an XFS file system
//! with project quotas, and then it refuses no volume with a size; every other engine does. So the check is to ask
//! for one: a container that never starts, with a small volume of that kind.

use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_sandbox_backend::{Isolation, label};
use uuid::Uuid;

use crate::engine::{ContainerMount, ContainerSpec, Engine, EngineError, MountKind, Purpose};
use crate::gvisor::PROBE_MEMORY;
use crate::{DockerConfig, start};

/// How long the check may take.
const PROBE_LIMIT: Duration = Duration::from_secs(20);

/// The size of the check's volume.
const PROBE_BYTES: u64 = 16 << 20;

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Disk {
    /// The engine takes a size for a volume, and holds it.
    pub(crate) sized: bool,
    /// Why a sandbox is not held to its size, or could get out of it.
    pub(crate) limit: Option<String>,
    /// The check could not run, so `limit` says nothing about the engine itself.
    pub(crate) unknown: bool,
}

impl Disk {
    fn open(limit: String, unknown: bool) -> Self {
        Self {
            sized: false,
            limit: Some(limit),
            unknown,
        }
    }
}

/// Asks the engine for a volume with a size. An engine that has none still runs sandboxes, without the limit.
pub(crate) async fn check<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    isolation: Isolation,
) -> Disk {
    let Some(image) = &config.probe_image else {
        return Disk::open(
            "no image is set to check the engine's disk limit with".to_owned(),
            true,
        );
    };
    let name = format!("{}{}", crate::PROBE_PREFIX, Uuid::now_v7().simple());
    let asked = async {
        // Only what the engine says of the volume speaks of its limit: whatever keeps the image from being looked at
        // does not.
        let found = engine
            .image(&image.reference, &image.digest)
            .await
            .map_err(|e| {
                EngineError::Unavailable(format!("the image could not be looked at: {e}"))
            })?;
        let Some(image) = found else {
            return Err(EngineError::NotFound(format!(
                "the image of the check: {}",
                image.reference
            )));
        };
        engine
            .create_container(&ContainerSpec {
                name: name.clone(),
                image,
                argv: vec![config.agent.display().to_string(), "kernel".to_owned()],
                labels: [(label::INSTALL.to_owned(), config.install.0.to_string())].into(),
                runtime: None,
                network: None,
                host_names: Vec::new(),
                purpose: Purpose::Sandbox,
                memory_bytes: PROBE_MEMORY,
                cpu_millis: 1000,
                tmp_bytes: 1 << 20,
                mounts: vec![ContainerMount {
                    kind: MountKind::Anonymous {
                        size: Some(PROBE_BYTES),
                    },
                    target: PathBuf::from(start::OWN_FOLDER),
                    read_only: false,
                }],
            })
            .await
    };
    let asked = tokio::time::timeout(PROBE_LIMIT, asked)
        .await
        .unwrap_or_else(|_| {
            Err(EngineError::Unavailable(format!(
                "no answer in {} seconds",
                PROBE_LIMIT.as_secs()
            )))
        });
    // What cannot be removed now, or not in time, is removed by the sweep of a later start.
    let _ = tokio::time::timeout(PROBE_LIMIT, engine.remove_container(&name)).await;
    match asked {
        Err(e @ EngineError::Refused(_)) => Disk::open(
            format!("the engine does not limit the size of a volume: {e}"),
            false,
        ),
        Err(e) => Disk::open(
            format!("the engine's disk limit could not be checked: {e}"),
            true,
        ),
        // The owner of a file may move it to another project, and with that out of the quota. gVisor does not pass
        // that call on.
        Ok(()) if isolation != Isolation::Gvisor => Disk {
            sized: true,
            limit: Some(
                "without gVisor a program can take its files out of the disk limit".to_owned(),
            ),
            unknown: false,
        },
        Ok(()) => Disk {
            sized: true,
            limit: None,
            unknown: false,
        },
    }
}
