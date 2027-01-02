// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a sandbox's network, container and agent are made from.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::{
    Egress, MountSource, Profile, SandboxError, SandboxSpec, label,
};
use krishiv_platform_types::{PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::{
    AgentConfig, EndRecord, Endpoint, Landlock, SandboxCommand, SandboxLimits, SandboxUser,
    Sensitive,
};

use crate::engine::{ContainerMount, ContainerSpec, HostName, MountKind, NetworkSpec, Purpose};
use crate::gvisor::Runtime;
use crate::mounts::TMP;
use crate::{AgentIdentity, DockerConfig, invalid, proxy, unavailable};

/// What the names of this backend's containers and networks begin with.
pub(crate) const PREFIX: &str = "krishiv-sbx-";

/// The port of the agent in every sandbox.
pub(crate) const AGENT_PORT: u16 = 17_423;

/// The port of a session's server, on the loopback address of its own network namespace.
const SERVER_PORT: u16 = 17_424;

/// The sandbox's own folder: a volume without a name, which goes with the container.
pub(crate) const OWN_FOLDER: &str = "/run/krishiv";

/// Whether user code may open internet sockets, as a label: `expose` reads it.
pub(crate) const INET: &str = "krishiv.ai/inet";

/// What the agent's first note says ([`AgentConfig::start_mark`]), as a label of the container: `output` looks for it.
/// It is made anew for each container, and nothing in a sandbox can read the labels.
pub(crate) const START_MARK: &str = "krishiv.ai/start-mark";

/// The user and group of user code.
const USER: SandboxUser = SandboxUser {
    uid: 10_001,
    gid: 10_001,
};

/// The end record in the archive that the engine makes of it: a header, the record and the padding, with room for the
/// extra headers some engines write.
pub(crate) const END_ARCHIVE_LIMIT: usize = 16 << 10;

pub(crate) fn name(id: SandboxId) -> String {
    format!("{PREFIX}{}", key(id))
}

/// What follows the prefix in the sandbox's name, and the sandbox's key in the egress proxy's list.
pub(crate) fn key(id: SandboxId) -> String {
    id.as_uuid().simple().to_string()
}

/// The path of a file in the sandbox's own folder.
fn own(path: &str) -> PathBuf {
    Path::new(OWN_FOLDER).join(path)
}

pub(crate) fn end_file() -> PathBuf {
    own("agent/end")
}

fn config_file() -> PathBuf {
    own("agent/config")
}

pub(crate) fn has_inet(spec: &SandboxSpec) -> bool {
    !matches!(spec.egress, Egress::DenyAll)
}

fn labels(spec: &SandboxSpec) -> BTreeMap<String, String> {
    [
        (label::INSTALL, spec.install.0.to_string()),
        (label::ORG, spec.org.as_uuid().to_string()),
        (label::WORKSPACE, spec.workspace.as_uuid().to_string()),
        (label::SANDBOX, spec.id.as_uuid().to_string()),
        (label::SPEC_HASH, spec.hash().as_str().to_owned()),
        (INET, has_inet(spec).to_string()),
    ]
    .map(|(key, value)| (key.to_owned(), value))
    .into()
}

pub(crate) fn network(spec: &SandboxSpec, proxied: bool) -> NetworkSpec {
    NetworkSpec {
        name: name(spec.id),
        // With the proxy, the proxy is the only way out.
        internal: proxied || !has_inet(spec),
        // The sandbox knows the proxy by its address.
        fixed_addresses: proxied,
        labels: labels(spec),
    }
}

pub(crate) fn container(
    spec: &SandboxSpec,
    config: &DockerConfig,
    image: String,
    runtime: &Runtime,
    sized: bool,
    proxy: Option<IpAddr>,
    start_mark: &str,
) -> ContainerSpec {
    let mut labels = labels(spec);
    labels.insert(START_MARK.to_owned(), start_mark.to_owned());
    let volumes = spec.mounts.iter().map(|mount| ContainerMount {
        kind: match &mount.source {
            MountSource::Path(path) => MountKind::Bind(path.clone()),
            MountSource::Volume(name) => MountKind::Volume(name.clone()),
        },
        target: mount.target.clone(),
        read_only: mount.read_only,
    });
    // The sandbox's own folder comes last, so nothing of the customer's lies over it.
    let own = ContainerMount {
        kind: MountKind::Anonymous {
            size: sized.then_some(spec.size.disk_bytes),
        },
        target: PathBuf::from(OWN_FOLDER),
        read_only: false,
    };
    ContainerSpec {
        name: name(spec.id),
        image,
        argv: vec![
            config.agent.display().to_string(),
            "run".to_owned(),
            config_file().display().to_string(),
        ],
        labels,
        runtime: runtime.name.clone(),
        network: Some(name(spec.id)),
        host_names: spec
            .in_cell_endpoints
            .iter()
            .map(|endpoint| endpoint.name.as_str())
            .chain(proxy.map(|_| proxy::HOST))
            .map(|name| HostName {
                name: name.to_owned(),
                address: proxy,
            })
            .collect(),
        purpose: Purpose::Sandbox,
        memory_bytes: spec.size.memory_bytes,
        cpu_millis: spec.size.cpu_millis,
        tmp_bytes: spec.size.memory_bytes / 2,
        mounts: volumes.chain([own]).collect(),
    }
}

/// The agent's configuration. `toward` is the sandbox's gateway: the agent listens on its one address on that side.
pub(crate) fn agent_config(
    spec: &SandboxSpec,
    config: &DockerConfig,
    identity: AgentIdentity,
    toward: IpAddr,
    proxied: bool,
    start_mark: &str,
) -> Result<Vec<u8>, SandboxError> {
    // The agent goes by the name alone, so one name for both would give a session's ingress the control channel.
    if spec.ingress_from.is_some() && config.callers.data.as_ref() == Some(&config.callers.control)
    {
        return Err(invalid(
            "the caller of a session's ports has the name of the caller that controls sandboxes",
        ));
    }
    let any = match toward {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let mut env = if proxied {
        proxy::variables(spec)
    } else {
        BTreeMap::new()
    };
    env.extend(spec.env.clone());
    let home = own("home");
    let values = own("values");
    let write = [home.clone(), PathBuf::from(TMP), values.clone()]
        .into_iter()
        .chain(
            spec.mounts
                .iter()
                .filter(|mount| !mount.read_only)
                .map(|mount| mount.target.clone()),
        )
        .collect();
    let agent = AgentConfig {
        version: AgentConfig::VERSION,
        sandbox: spec.id.to_string(),
        bootstrap: Sensitive::new(spec.bootstrap.expose()),
        endpoint: Endpoint::Tls {
            address: SocketAddr::new(any, AGENT_PORT),
            toward: Some(toward),
            certificate: identity.certificate,
            key: identity.key,
            client_ca: config.callers.ca.clone(),
            control: config.callers.control.clone(),
            // Never both: a spec with an ingress role is a session, and `manager_files` is for tasks.
            data: if spec.ingress_from.is_some() {
                config.callers.data.clone()
            } else {
                spec.manager_files.then(|| config.callers.control.clone())
            },
            local_callers: false,
        },
        identity_dir: own("identity"),
        home,
        values_file: (spec.profile == Profile::Task).then(|| values.join("values")),
        user: Some(USER),
        command: spec.command.clone().map(|argv| SandboxCommand {
            argv,
            is_work: !spec.has_server(),
            port: spec.has_server().then_some(SERVER_PORT),
        }),
        env,
        deadline_ms: spec.hard_limit_at.as_millisecond(),
        limits: SandboxLimits {
            inet: has_inet(spec),
            read: vec![PathBuf::from("/")],
            write,
            landlock: Landlock::BestEffort,
        },
        helper: config.helper.clone(),
        cgroup: Some(PathBuf::from("/sys/fs/cgroup")),
        end_on_stdin: false,
        end_file: Some(end_file()),
        start_mark: Some(start_mark.to_owned()),
    };
    agent
        .check()
        .map_err(|e| invalid(format!("the agent's configuration: {e}")))?;
    serde_json::to_vec(&agent)
        .map_err(|e| unavailable(format!("the agent's configuration is not written: {e}")))
}

/// The archive that fills the sandbox's own folder. `agent` is root's; the rest is the user's.
pub(crate) fn own_folder(agent_config: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = tar::Builder::new(Vec::new());
    let root = SandboxUser { uid: 0, gid: 0 };
    let folder = tar::EntryType::Directory;
    add(&mut archive, "agent/", folder, root, 0o700, &[])?;
    let file = tar::EntryType::Regular;
    add(
        &mut archive,
        "agent/config",
        file,
        root,
        0o400,
        agent_config,
    )?;
    for name in ["identity/", "home/", "values/"] {
        add(&mut archive, name, folder, USER, 0o700, &[])?;
    }
    archive.into_inner()
}

pub(crate) fn add(
    archive: &mut tar::Builder<Vec<u8>>,
    name: &str,
    kind: tar::EntryType,
    owner: SandboxUser,
    mode: u32,
    content: &[u8],
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_uid(owner.uid.into());
    header.set_gid(owner.gid.into());
    header.set_mode(mode);
    header.set_mtime(Timestamp::now().as_second().try_into().unwrap_or_default());
    header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
    archive.append_data(&mut header, name, content)
}

/// The end record in the archive of its file. One that cannot be read says nothing.
pub(crate) fn end_record(archive: &[u8]) -> Option<EndRecord> {
    let mut archive = tar::Archive::new(archive);
    let mut entry = archive.entries().ok()?.next()?.ok()?;
    if !entry.header().entry_type().is_file()
        || usize::try_from(entry.size()).ok()? != EndRecord::LEN
    {
        return None;
    }
    let mut record = [0; EndRecord::LEN];
    io::Read::read_exact(&mut entry, &mut record).ok()?;
    EndRecord::decode(&record)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use krishiv_sandbox_protocol::End;

    use super::*;

    #[test]
    fn only_root_can_read_the_configuration() {
        let archive = own_folder(b"secret").expect("an archive");
        let mut archive = tar::Archive::new(archive.as_slice());
        let mut seen = Vec::new();
        for entry in archive.entries().expect("entries") {
            let entry = entry.expect("an entry");
            let header = entry.header();
            let path = entry.path().expect("a path").display().to_string();
            let owner = header.uid().expect("an owner");
            seen.push((path, owner, header.mode().expect("a mode")));
        }
        let user = u64::from(USER.uid);
        let want = [
            ("agent/", 0, 0o700),
            ("agent/config", 0, 0o400),
            ("identity/", user, 0o700),
            ("home/", user, 0o700),
            ("values/", user, 0o700),
        ];
        assert_eq!(
            seen,
            want.map(|(path, owner, mode)| (path.to_owned(), owner, mode))
        );
    }

    #[test]
    fn an_end_record_is_a_file_of_its_exact_length() {
        let record = EndRecord {
            end: End::Exited(7),
            at_ms: 5,
        };
        let archive = |kind, content: &[u8]| {
            let mut archive = tar::Builder::new(Vec::new());
            add(&mut archive, "end", kind, USER, 0o600, content).expect("an entry");
            archive.into_inner().expect("an archive")
        };
        let file = tar::EntryType::Regular;
        let bytes = record.encode();
        assert_eq!(end_record(&archive(file, &bytes)), Some(record));
        let mut long = bytes.to_vec();
        long.push(0);
        assert_eq!(end_record(&archive(file, &long)), None);
        assert_eq!(end_record(&archive(file, &[])), None);
        assert_eq!(end_record(&archive(tar::EntryType::Symlink, &[])), None);
        assert_eq!(end_record(b"no archive"), None);
        assert_eq!(end_record(&[]), None);
    }
}
