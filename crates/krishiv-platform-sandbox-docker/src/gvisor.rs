// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which runtime the sandboxes get, and the isolation class that follows. The name of a runtime proves nothing, so
//! gVisor counts only after a container under it has seen another kernel than this machine's.

use std::time::Duration;

use krishiv_platform_sandbox_backend::{Isolation, label};
use uuid::Uuid;

use crate::DockerConfig;
use crate::engine::{ContainerSpec, ContainerStatus, Engine, EngineError, EngineInfo, Purpose};

/// The name under which gVisor is installed.
const RUNSC: &str = "runsc";

/// How long the check may take.
const PROBE_LIMIT: Duration = Duration::from_secs(20);

/// The time between two looks at the check's container.
const PROBE_PAUSE: Duration = Duration::from_millis(100);

/// The check needs little memory; gVisor's own processes count too.
pub(crate) const PROBE_MEMORY: u64 = 256 << 20;

/// What the sandboxes run under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Runtime {
    /// The runtime's name; `None` for the engine's default.
    pub(crate) name: Option<String>,
    pub(crate) isolation: Isolation,
    /// Why it is not more.
    pub(crate) limit: Option<String>,
    /// The check could not run, so `limit` says nothing about the engine itself.
    pub(crate) unknown: bool,
}

impl Runtime {
    fn process(limit: String) -> Self {
        Self {
            name: None,
            isolation: Isolation::Process,
            limit: Some(limit),
            unknown: false,
        }
    }

    fn unchecked(limit: String) -> Self {
        Self {
            unknown: true,
            ..Self::process(limit)
        }
    }
}

/// Chooses the runtime. An engine on which the check fails still runs sandboxes, with the lower class and the reason.
pub(crate) async fn choose<E: Engine>(
    engine: &E,
    config: &DockerConfig,
    info: &EngineInfo,
) -> Runtime {
    if !info.runtimes.iter().any(|name| name == RUNSC) {
        return Runtime::process("gVisor (runsc) is not installed in the Docker Engine".to_owned());
    }
    let Some(image) = &config.probe_image else {
        return Runtime::unchecked(
            "gVisor (runsc) is installed, but no image is set to check it with".to_owned(),
        );
    };
    let resolved = match engine.image(&image.reference, &image.digest).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            return Runtime::unchecked(format!(
                "gVisor (runsc) is installed, but the image to check it with is missing: {}",
                image.reference
            ));
        }
        Err(e) => return Runtime::unchecked(format!("the check of gVisor (runsc) failed: {e}")),
    };
    let name = format!("{}{}", crate::PROBE_PREFIX, Uuid::now_v7().simple());
    let probe = ContainerSpec {
        name: name.clone(),
        image: resolved,
        argv: vec![config.agent.display().to_string(), "kernel".to_owned()],
        labels: [(label::INSTALL.to_owned(), config.install.0.to_string())].into(),
        runtime: Some(RUNSC.to_owned()),
        network: None,
        host_names: Vec::new(),
        purpose: Purpose::Sandbox,
        memory_bytes: PROBE_MEMORY,
        cpu_millis: 1000,
        tmp_bytes: 1 << 20,
        mounts: Vec::new(),
    };
    let seen = match tokio::time::timeout(PROBE_LIMIT, said(engine, &probe, 1024)).await {
        Ok(seen) => seen,
        Err(_) => Err(EngineError::Unavailable(format!(
            "no answer in {} seconds",
            PROBE_LIMIT.as_secs()
        ))),
    };
    // What cannot be removed now, or not in time, is removed by the sweep of a later start.
    let _ = tokio::time::timeout(PROBE_LIMIT, engine.remove_container(&name)).await;
    match seen {
        Ok(seen) if seen.is_empty() || info.kernel.is_empty() => Runtime::unchecked(
            "the check of gVisor (runsc) did not show which kernel a sandbox has".to_owned(),
        ),
        Ok(seen) if seen == info.kernel => Runtime::process(
            "the runtime runsc gives a sandbox this machine's kernel, so it is not gVisor"
                .to_owned(),
        ),
        Ok(_) => Runtime {
            name: Some(RUNSC.to_owned()),
            isolation: Isolation::Gvisor,
            limit: None,
            unknown: false,
        },
        Err(e) => Runtime::unchecked(format!("the check of gVisor (runsc) failed: {e}")),
    }
}

/// What a container prints until it ends, which has to be well; the last `limit` bytes of it.
pub(crate) async fn said<E: Engine>(
    engine: &E,
    probe: &ContainerSpec,
    limit: usize,
) -> Result<String, EngineError> {
    engine.create_container(probe).await?;
    engine.start(&probe.name).await?;
    loop {
        let found = engine
            .container(&probe.name)
            .await?
            .ok_or_else(|| EngineError::NotFound("the container of the check".to_owned()))?;
        if found.status == ContainerStatus::Exited {
            let output = engine.output(&probe.name, limit).await?;
            return match found.exit_code {
                Some(0) => Ok(output.trim().to_owned()),
                _ => Err(EngineError::Unavailable(output)),
            };
        }
        tokio::time::sleep(PROBE_PAUSE).await;
    }
}
