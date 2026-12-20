// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a volume may be mounted. The agent runs as root, and the content of a volume is the customer's: a volume in
//! place of the agent, of a library it loads or of its own folder would give user code the agent's rights.

use std::path::{Path, PathBuf};

use krishiv_platform_sandbox_backend::{MountSource, SandboxError, SandboxSpec};

use crate::engine::{Engine, PathKind};
use crate::start::OWN_FOLDER;
use crate::{DockerConfig, engine_error, invalid};

/// The folders of the system in the image. Nothing is mounted over one or inside one.
const SYSTEM: [&str; 14] = [
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/root",
    "/run", "/sbin", "/sys", "/usr",
];

/// The folder that is a file system in memory.
pub(crate) const TMP: &str = "/tmp";

/// Checks what can be said without the image.
pub(crate) fn check(spec: &SandboxSpec, config: &DockerConfig) -> Result<(), SandboxError> {
    for (at, mount) in spec.mounts.iter().enumerate() {
        let target = mount.target.as_path();
        let refused = |why: &str| Err(invalid(format!("mount at {}: {why}", target.display())));
        if target.to_str().is_none() {
            return refused("the path is not valid text");
        }
        if target == Path::new(TMP) {
            return refused("the sandbox has a folder in memory there");
        }
        if SYSTEM
            .iter()
            .any(|folder| overlap(target, Path::new(folder)))
        {
            return refused("a folder of the system is there");
        }
        if overlap(target, &config.agent) || overlap(target, &config.helper) {
            return refused("the sandbox's own programs are there");
        }
        if spec
            .mounts
            .iter()
            .skip(at + 1)
            .any(|other| overlap(target, &other.target))
        {
            return refused("another mount is above it or inside it");
        }
        if let MountSource::Path(source) = &mount.source
            && real(&config.socket).starts_with(real(source))
        {
            return refused("the source holds the socket of the container engine");
        }
    }
    Ok(())
}

/// Refuses a container in which a link leads a mount, or one of the sandbox's own paths, to another place. Called
/// between its creation and its start, when its files are those of the image.
pub(crate) async fn check_links<E: Engine>(
    engine: &E,
    container: &str,
    spec: &SandboxSpec,
    config: &DockerConfig,
) -> Result<(), SandboxError> {
    let own = [
        Path::new(OWN_FOLDER),
        Path::new(TMP),
        &config.agent,
        &config.helper,
    ];
    let targets = spec.mounts.iter().map(|mount| mount.target.as_path());
    for path in own.into_iter().chain(targets) {
        if let Some(link) = first_link(engine, container, path).await? {
            return Err(invalid(format!(
                "{}: {} is a link in the image",
                path.display(),
                link.display()
            )));
        }
    }
    Ok(())
}

async fn first_link<E: Engine>(
    engine: &E,
    container: &str,
    path: &Path,
) -> Result<Option<PathBuf>, SandboxError> {
    let mut at = PathBuf::from("/");
    for part in path.components().skip(1) {
        at.push(part);
        let text = at
            .to_str()
            .ok_or_else(|| invalid(format!("{}: not valid text", at.display())))?;
        match engine
            .path(container, text)
            .await
            .map_err(|e| engine_error(&e))?
        {
            // The engine makes the rest as folders.
            PathKind::Missing => return Ok(None),
            PathKind::Link => return Ok(Some(at)),
            PathKind::Other => {}
        }
    }
    Ok(None)
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The path without links. One that does not exist stays as it is: the engine refuses it.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}
