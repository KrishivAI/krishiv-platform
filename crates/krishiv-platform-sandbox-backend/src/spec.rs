// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a backend is given to make one sandbox. Everything in it is resolved: paths, digests, addresses.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_types::{OrgId, PlatformId, SandboxId, WorkspaceId};
use sha2::{Digest, Sha256};

use crate::InstallId;
use crate::caps::{EgressEnforcement, ImageKind};

/// What a sandbox is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// A notebook's kernel: used over the data channel and one port, until it is idle or stopped.
    Session,
    /// One attempt of a job task: runs its command and ends.
    Task,
}

impl Profile {
    /// Every profile.
    pub const ALL: &[Self] = &[Self::Session, Self::Task];

    /// The profile as the row and the token's claim write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Task => "task",
        }
    }
}

/// What the sandbox's files come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    /// This machine's own programs (`local-process`).
    Host,
    /// A container image, pinned.
    Pinned {
        /// The name it is pulled by.
        reference: String,
        /// `sha256:` and 64 lower-case hex digits: what runs, whatever the name points at now.
        digest: String,
    },
}

impl Image {
    /// Its kind.
    #[must_use]
    pub const fn kind(&self) -> ImageKind {
        match self {
            Self::Host => ImageKind::Host,
            Self::Pinned { .. } => ImageKind::Pinned,
        }
    }
}

/// The size a sandbox runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxSize {
    /// CPU in thousandths of a core.
    pub cpu_millis: u32,
    /// Memory in bytes.
    pub memory_bytes: u64,
    /// Scratch disk in bytes.
    pub disk_bytes: u64,
}

/// Where a mount's files are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    /// A folder of this machine.
    Path(PathBuf),
    /// A volume the backend attaches by name.
    Volume(String),
}

/// One folder put into a sandbox. Never a storage key: the platform resolved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Where the files are.
    pub source: MountSource,
    /// The absolute path in the sandbox.
    pub target: PathBuf,
    /// Whether the sandbox may only read.
    pub read_only: bool,
}

/// A range of addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpRange {
    /// Its first address.
    pub network: IpAddr,
    /// How many leading bits are fixed.
    pub prefix: u8,
}

/// One host of an [`Egress::Allowlist`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AllowedHost {
    /// Its exact name.
    pub name: String,
    /// The one port it is reached on, over TLS only. Without one: HTTP on 80 and HTTPS on 443.
    pub port: Option<u16>,
}

impl AllowedHost {
    /// A host on the ports of the web.
    #[must_use]
    pub fn web(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            port: None,
        }
    }

    /// The host written as `text`: an exact name in lower case, with `:port` for one port over TLS. `None` for
    /// anything else: a wildcard, an address, a scheme, a path.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (name, port) = match text.split_once(':') {
            Some((name, port)) => {
                let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
                let port = port.parse::<u16>().ok().filter(|p| digits && *p != 0)?;
                (name, Some(port))
            }
            None => (text, None),
        };
        is_host_name(name).then(|| Self {
            name: name.to_owned(),
            port,
        })
    }
}

/// What a sandbox may reach outside its [in-cell endpoints](InCellEndpoint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Egress {
    /// Nothing at all, in-cell endpoints included.
    DenyAll,
    /// These hosts. An empty list is allowed: only the in-cell endpoints are
    /// left.
    Allowlist(BTreeSet<AllowedHost>),
    /// Every address but these ranges, over HTTP and HTTPS.
    OpenMinus(Vec<IpRange>),
}

impl Egress {
    /// The enforcement a backend needs to hold this policy.
    #[must_use]
    pub const fn enforcement(&self) -> EgressEnforcement {
        match self {
            Self::DenyAll => EgressEnforcement::DenyAll,
            Self::Allowlist(_) | Self::OpenMinus(_) => EgressEnforcement::Allowlist,
        }
    }
}

/// One address inside the cell a sandbox may reach (the router, the gateway), by the name its code uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InCellEndpoint {
    /// The name, as `endpoints.json` and the sandbox's hosts file have it.
    pub name: String,
    /// The host it leads to.
    pub host: String,
    /// The port, on both sides.
    pub port: u16,
}

/// The data-plane role whose certificate opens a sandbox's data channel and its port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IngressRole {
    /// The kernel relay.
    KernelRelay,
}

/// What the manager opens the control channel with the first time. Never printed, and not in the
/// [hash](SandboxSpec::hash).
#[derive(Clone)]
pub struct BootstrapCredential(String);

impl BootstrapCredential {
    /// The credential the manager made.
    #[must_use]
    pub fn new(credential: String) -> Self {
        Self(credential)
    }

    /// The credential itself, for the one file or pipe the agent reads it from. Never an argument or a variable:
    /// other programs of the machine can read those.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BootstrapCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A spec's hash ([`SandboxSpec::hash`]): 64 lower-case hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SpecHash(String);

impl SpecHash {
    /// The digits, for the label and the row.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Everything a backend needs to create one sandbox.
#[derive(Debug, Clone)]
pub struct SandboxSpec {
    /// The sandbox: the key `create` is idempotent on.
    pub id: SandboxId,
    /// Its organization, for the label.
    pub org: OrgId,
    /// Its workspace, for the label.
    pub workspace: WorkspaceId,
    /// The install, for the label.
    pub install: InstallId,
    /// What it is for.
    pub profile: Profile,
    /// What its files come from.
    pub image: Image,
    /// Its size.
    pub size: SandboxSize,
    /// What the agent runs at the start: the work of a [`Profile::Task`], or the server of a [`Profile::Session`]. The
    /// server finds its port in `PORT`, listens on the loopback address and is reached over the data channel only. It
    /// needs a network, and a session may do without one.
    pub command: Option<Vec<String>>,
    /// Variables of the user code. Never a secret: those are files of the identity directory.
    pub env: BTreeMap<String, String>,
    /// Folders put into it.
    pub mounts: Vec<Mount>,
    /// What it may reach outside the cell.
    pub egress: Egress,
    /// What it may reach inside the cell. Empty with [`Egress::DenyAll`].
    pub in_cell_endpoints: Vec<InCellEndpoint>,
    /// Who may open its data channel and port; nobody without one, but for `manager_files`.
    pub ingress_from: Option<IngressRole>,
    /// Whether the sandbox manager opens the data channel of this [`Profile::Task`], to put the files its command reads
    /// and to take the files it leaves. The port stays closed.
    pub manager_files: bool,
    /// What the control channel opens with the first time.
    pub bootstrap: BootstrapCredential,
    /// How long it may be idle, in whole seconds. The manager enforces it.
    pub idle_limit: Option<Duration>,
    /// When it ends whatever happens, in whole microseconds. The agent enforces it, also while `platformd` is down.
    /// `Timestamp::now()` is finer: cut it first, or [`validate`](Self::validate) answers [`SpecProblem::Precision`].
    pub hard_limit_at: Timestamp,
    /// The operating-system user it runs as (`sandboxes.local_uid`, from `sandbox.local_users`). Only
    /// `local-process` takes one. A row keeps one user for its whole life, so it is in the hash.
    pub local_user: Option<u32>,
}

/// Why a spec is refused before any backend sees it. The manager builds specs, so each of these is a bug or a
/// request it should have refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpecProblem {
    /// A size of 0.
    #[error("the size has a part that is 0")]
    Size,
    /// A task without a command, or an empty one.
    #[error("a task has a command, and no command is empty")]
    Command,
    /// A session's server with [`Egress::DenyAll`]: it could not listen.
    #[error("a server needs a network")]
    Server,
    /// A variable whose name is empty or holds `=`, or a NUL byte in a command, a name or a value.
    #[error("a command or a variable holds a character it cannot")]
    Text,
    /// An image digest that is not `sha256:` and 64 lower-case hex digits.
    #[error("the image is not pinned by a sha256 digest")]
    Image,
    /// A mount whose paths are not absolute and plain, that shares its target, or that covers the sandbox's own
    /// folder.
    #[error("the mount at {} is not allowed", .0.display())]
    Mount(PathBuf),
    /// A host that is not a plain lower-case name.
    #[error("`{0}` is not a host name")]
    Host(String),
    /// An allowed host with port 0.
    #[error("the host `{0}` has no port")]
    HostPort(String),
    /// A range whose prefix is too long or whose address has bits after it.
    #[error("{0}/{1} is not a range of addresses")]
    Range(IpAddr, u8),
    /// [`Egress::OpenMinus`] without a range: it would open the cell itself.
    #[error("an open network must name the ranges it refuses")]
    OpenToAll,
    /// [`Egress::DenyAll`] with in-cell endpoints.
    #[error("a sandbox without a network has no in-cell endpoints")]
    DeniedEndpoints,
    /// A session nobody may reach, or a task somebody may.
    #[error("a session names who reaches it and a task nobody")]
    Ingress,
    /// A session whose data channel the manager opens: it is the ingress role's alone.
    #[error("the manager moves files of a task only")]
    ManagerFiles,
    /// An in-cell endpoint with port 0, or with the name of another one.
    #[error("the in-cell endpoint `{0}` has no port or is named twice")]
    Endpoint(String),
    /// A limit finer than the row keeps it: the spec made again from the row would have another hash.
    #[error("a limit is finer than it is stored")]
    Precision,
    /// The user root.
    #[error("a sandbox never runs as root")]
    Root,
}

/// The folder of the identity files and the agent, in every sandbox: no mount may cover it or lie in it.
const OWN_FOLDER: &str = "/run/krishiv";

/// The first line of the hash's input. A change of the encoding changes it, so hashes of the two never meet.
const HASH_VERSION: &str = "krishiv-sandbox-spec-v1";

impl SandboxSpec {
    /// Whether its command is a server, and not the work itself.
    #[must_use]
    pub fn has_server(&self) -> bool {
        self.profile == Profile::Session && self.command.is_some()
    }

    /// Checks what holds on every backend.
    ///
    /// # Errors
    /// The first [`SpecProblem`].
    pub fn validate(&self) -> Result<(), SpecProblem> {
        let SandboxSize {
            cpu_millis,
            memory_bytes,
            disk_bytes,
        } = self.size;
        if cpu_millis == 0 || memory_bytes == 0 || disk_bytes == 0 {
            return Err(SpecProblem::Size);
        }
        let program = self
            .command
            .as_ref()
            .map(|c| c.first().is_some_and(|p| !p.is_empty()));
        if program == Some(false) || (program.is_none() && self.profile == Profile::Task) {
            return Err(SpecProblem::Command);
        }
        let bad_name = |name: &String| name.is_empty() || name.contains(['=', '\0']);
        if self.command.iter().flatten().any(|a| a.contains('\0'))
            || self
                .env
                .iter()
                .any(|(k, v)| bad_name(k) || v.contains('\0'))
        {
            return Err(SpecProblem::Text);
        }
        if let Image::Pinned { digest, .. } = &self.image
            && !is_sha256(digest)
        {
            return Err(SpecProblem::Image);
        }
        self.validate_mounts()?;
        self.validate_network()?;
        if self.has_server() && self.egress == Egress::DenyAll {
            return Err(SpecProblem::Server);
        }
        self.validate_limits()?;
        if self.ingress_from.is_some() != (self.profile == Profile::Session) {
            return Err(SpecProblem::Ingress);
        }
        if self.manager_files && self.profile != Profile::Task {
            return Err(SpecProblem::ManagerFiles);
        }
        if self.local_user == Some(0) {
            return Err(SpecProblem::Root);
        }
        Ok(())
    }

    fn validate_mounts(&self) -> Result<(), SpecProblem> {
        let own = Path::new(OWN_FOLDER);
        let mut targets = BTreeSet::new();
        for mount in &self.mounts {
            let target = &mount.target;
            let source_ok = match &mount.source {
                MountSource::Path(path) => is_plain(path),
                MountSource::Volume(name) => !name.is_empty(),
            };
            if !source_ok
                || !is_plain(target)
                || own.starts_with(target)
                || target.starts_with(own)
                || !targets.insert(target)
            {
                return Err(SpecProblem::Mount(target.clone()));
            }
        }
        Ok(())
    }

    fn validate_network(&self) -> Result<(), SpecProblem> {
        match &self.egress {
            Egress::DenyAll if !self.in_cell_endpoints.is_empty() => {
                return Err(SpecProblem::DeniedEndpoints);
            }
            Egress::DenyAll => {}
            Egress::Allowlist(hosts) => {
                if let Some(bad) = hosts.iter().find(|h| !is_host_name(&h.name)) {
                    return Err(SpecProblem::Host(bad.name.clone()));
                }
                if let Some(bad) = hosts.iter().find(|h| h.port == Some(0)) {
                    return Err(SpecProblem::HostPort(bad.name.clone()));
                }
            }
            Egress::OpenMinus(ranges) if ranges.is_empty() => return Err(SpecProblem::OpenToAll),
            Egress::OpenMinus(ranges) => {
                if let Some(bad) = ranges.iter().find(|r| !r.is_exact()) {
                    return Err(SpecProblem::Range(bad.network, bad.prefix));
                }
            }
        }
        let mut names = BTreeSet::new();
        for endpoint in &self.in_cell_endpoints {
            if !is_host_name(&endpoint.name) {
                return Err(SpecProblem::Host(endpoint.name.clone()));
            }
            // It leads to a name or an address (`127.0.0.1` under `local-process`).
            if !is_host_name(&endpoint.host) && endpoint.host.parse::<IpAddr>().is_err() {
                return Err(SpecProblem::Host(endpoint.host.clone()));
            }
            if endpoint.port == 0 || !names.insert(&endpoint.name) {
                return Err(SpecProblem::Endpoint(endpoint.name.clone()));
            }
        }
        Ok(())
    }

    /// The row keeps the idle limit in seconds and the hard limit in microseconds.
    fn validate_limits(&self) -> Result<(), SpecProblem> {
        let whole = self.idle_limit.is_none_or(|l| l.subsec_nanos() == 0)
            && self.hard_limit_at.as_nanosecond() % 1000 == 0;
        if whole {
            Ok(())
        } else {
            Err(SpecProblem::Precision)
        }
    }

    /// The spec's hash: SHA-256 over every field but the [bootstrap credential](BootstrapCredential). Two specs
    /// with the same hash ask for the same sandbox.
    #[must_use]
    pub fn hash(&self) -> SpecHash {
        // Taken apart by name: a field added to the spec does not compile until it is hashed, or left out here on
        // purpose.
        let Self {
            id,
            org,
            workspace,
            install,
            profile,
            image,
            size,
            command,
            env,
            mounts,
            egress,
            in_cell_endpoints,
            ingress_from,
            manager_files,
            bootstrap: _,
            idle_limit,
            hard_limit_at,
            local_user,
        } = self;
        let mut h = Hasher::new();
        for id in [id.as_uuid(), org.as_uuid(), workspace.as_uuid(), install.0] {
            h.bytes(id.as_bytes());
        }
        h.text(profile.as_str());
        match image {
            Image::Host => h.tag(0),
            Image::Pinned { reference, digest } => {
                h.tag(1);
                h.text(reference);
                h.text(digest);
            }
        }
        h.number(size.cpu_millis.into());
        h.number(size.memory_bytes);
        h.number(size.disk_bytes);
        h.option(command.as_ref(), |h, command| {
            h.list(command, |h, arg| h.text(arg));
        });
        h.list(env, |h, (name, value)| {
            h.text(name);
            h.text(value);
        });
        h.list(mounts, |h, mount| {
            match &mount.source {
                MountSource::Path(path) => {
                    h.tag(0);
                    h.path(path);
                }
                MountSource::Volume(name) => {
                    h.tag(1);
                    h.text(name);
                }
            }
            h.path(&mount.target);
            h.tag(mount.read_only.into());
        });
        match egress {
            Egress::DenyAll => h.tag(0),
            Egress::Allowlist(hosts) => {
                h.tag(1);
                h.list(hosts, |h, host| {
                    h.text(&host.name);
                    h.option(host.port.as_ref(), |h, port| h.number((*port).into()));
                });
            }
            Egress::OpenMinus(ranges) => {
                h.tag(2);
                h.list(ranges, |h, range| {
                    h.text(&range.network.to_string());
                    h.tag(range.prefix);
                });
            }
        }
        h.list(in_cell_endpoints, |h, endpoint| {
            h.text(&endpoint.name);
            h.text(&endpoint.host);
            h.number(endpoint.port.into());
        });
        h.option(ingress_from.as_ref(), |h, role| match role {
            IngressRole::KernelRelay => h.text("kernel_relay"),
        });
        h.option(idle_limit.as_ref(), |h, limit| {
            h.bytes(&limit.as_nanos().to_be_bytes());
        });
        h.bytes(&hard_limit_at.as_nanosecond().to_be_bytes());
        h.option(local_user.as_ref(), |h, uid| h.number(u64::from(*uid)));
        // Only when it is set: the specs from before this field keep their hash.
        if *manager_files {
            h.text("manager_files");
        }
        h.finish()
    }
}

impl IpRange {
    /// Whether the prefix fits the address and every bit after it is 0.
    fn is_exact(self) -> bool {
        let (bits, width) = match self.network {
            IpAddr::V4(a) => (u128::from(u32::from(a)) << 96, 32),
            IpAddr::V6(a) => (u128::from(a), 128),
        };
        self.prefix <= width && bits.checked_shl(self.prefix.into()).unwrap_or(0) == 0
    }
}

fn is_sha256(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// An absolute path without `.` or `..`, and without a NUL byte.
fn is_plain(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && !path.as_os_str().as_encoded_bytes().contains(&0)
}

/// A host name of the DNS in lower case: no wildcard, no address, no port.
pub(crate) fn is_host_name(name: &str) -> bool {
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let last = name.rsplit('.').next().unwrap_or_default();
    name.len() <= 253
        && name.split('.').all(label_ok)
        // `10.0.0.1` and `127.0.0.0x1` have the form of a name; a resolver would take them as addresses.
        && !last.bytes().all(|b| b.is_ascii_digit())
        && !last.starts_with("0x")
}

/// SHA-256 over values that cannot run into each other: every text has its length before it, every list its count,
/// every choice its tag.
struct Hasher(Sha256);

impl Hasher {
    fn new() -> Self {
        let mut h = Self(Sha256::new());
        h.text(HASH_VERSION);
        h
    }

    fn tag(&mut self, tag: u8) {
        self.0.update([tag]);
    }

    fn number(&mut self, n: u64) {
        self.0.update(n.to_be_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.number(bytes.len() as u64);
        self.0.update(bytes);
    }

    fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    fn path(&mut self, path: &Path) {
        self.bytes(path.as_os_str().as_encoded_bytes());
    }

    fn option<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Self, &T)) {
        match value {
            None => self.tag(0),
            Some(value) => {
                self.tag(1);
                write(self, value);
            }
        }
    }

    fn list<I>(&mut self, items: I, mut write: impl FnMut(&mut Self, I::Item))
    where
        I: IntoIterator<IntoIter: ExactSizeIterator>,
    {
        let items = items.into_iter();
        self.number(items.len() as u64);
        for item in items {
            write(self, item);
        }
    }

    fn finish(self) -> SpecHash {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for b in self.0.finalize() {
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
        SpecHash(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use uuid::Uuid;

    use super::*;

    type Change = fn(&mut SandboxSpec);

    fn digest(c: char) -> String {
        format!("sha256:{}", c.to_string().repeat(64))
    }

    fn range(text: &str, prefix: u8) -> IpRange {
        IpRange {
            network: text.parse().unwrap_or(IpAddr::from([255, 255, 255, 255])),
            prefix,
        }
    }

    /// A session with something in every field.
    fn session() -> SandboxSpec {
        SandboxSpec {
            id: SandboxId::from_uuid(Uuid::from_u128(1)),
            org: OrgId::from_uuid(Uuid::from_u128(2)),
            workspace: WorkspaceId::from_uuid(Uuid::from_u128(3)),
            install: InstallId(Uuid::from_u128(4)),
            profile: Profile::Session,
            image: Image::Pinned {
                reference: "registry/python".into(),
                digest: digest('a'),
            },
            size: SandboxSize {
                cpu_millis: 1000,
                memory_bytes: 4 << 30,
                disk_bytes: 10 << 30,
            },
            command: None,
            env: BTreeMap::from([("LANG".into(), "C.UTF-8".into())]),
            mounts: vec![Mount {
                source: MountSource::Path("/data/volumes/v1".into()),
                target: "/volumes/v1".into(),
                read_only: true,
            }],
            egress: Egress::OpenMinus(vec![range("10.0.0.0", 8), range("fc00::", 7)]),
            in_cell_endpoints: vec![InCellEndpoint {
                name: "krishiv-connect".into(),
                host: "127.0.0.1".into(),
                port: 15002,
            }],
            ingress_from: Some(IngressRole::KernelRelay),
            manager_files: false,
            bootstrap: BootstrapCredential::new("hidden-bootstrap".into()),
            idle_limit: Some(Duration::from_secs(3600)),
            hard_limit_at: Timestamp::UNIX_EPOCH,
            local_user: Some(20_001),
        }
    }

    fn task() -> SandboxSpec {
        SandboxSpec {
            profile: Profile::Task,
            command: Some(vec!["python".into(), "main.py".into()]),
            ingress_from: None,
            ..session()
        }
    }

    #[test]
    fn a_session_and_a_task_are_accepted() {
        assert_eq!(session().validate(), Ok(()));
        assert_eq!(task().validate(), Ok(()));
        let with_files = SandboxSpec {
            manager_files: true,
            ..task()
        };
        assert_eq!(with_files.validate(), Ok(()));
        let alone = SandboxSpec {
            egress: Egress::DenyAll,
            in_cell_endpoints: Vec::new(),
            image: Image::Host,
            local_user: None,
            ..task()
        };
        assert_eq!(alone.validate(), Ok(()));
        let no_hosts = SandboxSpec {
            egress: Egress::Allowlist(BTreeSet::new()),
            ..session()
        };
        assert_eq!(no_hosts.validate(), Ok(()));
        let server = SandboxSpec {
            command: Some(vec!["python".into()]),
            ..session()
        };
        assert_eq!(server.validate(), Ok(()));
        assert!(server.has_server() && !session().has_server() && !task().has_server());
    }

    /// What the setting's write takes, a sandbox takes too: a list that was stored never fails the task that reads it.
    #[test]
    fn a_stored_list_of_hosts_is_accepted() {
        let longest = [["a"; 63].concat(), ["b"; 63].concat(), "example".into()].join(".");
        let stored = serde_json::json!([
            {"name": "pypi.org", "port": null},
            {"name": "packages.example.com", "port": 1},
            {"name": "packages.example.com", "port": 65535},
            {"name": "localhost"},
            {"name": longest},
        ]);
        let spec = AllowedHost::list(&stored).map(|hosts| SandboxSpec {
            egress: Egress::Allowlist(hosts),
            ..task()
        });
        assert_eq!(spec.map(|s| s.validate()), Ok(Ok(())));
    }

    #[test]
    fn what_no_backend_may_run_is_refused() {
        let cases: Vec<(Change, SpecProblem)> = vec![
            (|s| s.size.cpu_millis = 0, SpecProblem::Size),
            (|s| s.size.memory_bytes = 0, SpecProblem::Size),
            (|s| s.size.disk_bytes = 0, SpecProblem::Size),
            (|s| s.command = Some(Vec::new()), SpecProblem::Command),
            (
                |s| s.command = Some(vec![String::new()]),
                SpecProblem::Command,
            ),
            (
                |s| {
                    s.command = Some(vec!["x".into()]);
                    s.egress = Egress::DenyAll;
                    s.in_cell_endpoints = Vec::new();
                },
                SpecProblem::Server,
            ),
            (
                |s| {
                    s.env.insert("A=B".into(), "c".into());
                },
                SpecProblem::Text,
            ),
            (
                |s| {
                    s.env.insert("A".into(), "b\0c".into());
                },
                SpecProblem::Text,
            ),
            (
                |s| {
                    s.image = Image::Pinned {
                        reference: "python".into(),
                        digest: "latest".into(),
                    }
                },
                SpecProblem::Image,
            ),
            (
                |s| s.egress = Egress::OpenMinus(Vec::new()),
                SpecProblem::OpenToAll,
            ),
            (|s| s.egress = Egress::DenyAll, SpecProblem::DeniedEndpoints),
            (|s| s.ingress_from = None, SpecProblem::Ingress),
            (|s| s.manager_files = true, SpecProblem::ManagerFiles),
            (|s| s.local_user = Some(0), SpecProblem::Root),
        ];
        for (change, problem) in cases {
            let mut spec = session();
            change(&mut spec);
            assert_eq!(spec.validate(), Err(problem));
        }
        for (change, problem) in [
            ((|s| s.command = None) as Change, SpecProblem::Command),
            (|s| s.command = Some(Vec::new()), SpecProblem::Command),
            (
                |s| s.command = Some(vec![String::new()]),
                SpecProblem::Command,
            ),
            (
                |s| s.command = Some(vec!["a".into(), "b\0".into()]),
                SpecProblem::Text,
            ),
            (
                |s| s.ingress_from = Some(IngressRole::KernelRelay),
                SpecProblem::Ingress,
            ),
        ] {
            let mut spec = task();
            change(&mut spec);
            assert_eq!(spec.validate(), Err(problem));
        }
    }

    #[test]
    fn a_mount_stays_out_of_the_sandboxes_own_folder() {
        let at = |source: &str, target: &str| {
            let mut spec = session();
            spec.mounts = vec![Mount {
                source: MountSource::Path(source.into()),
                target: target.into(),
                read_only: true,
            }];
            spec.validate()
        };
        assert_eq!(at("/data/v", "/volumes/v"), Ok(()));
        assert_eq!(at("/data/v", "/run/krishiv-other"), Ok(()));
        for target in [
            "/",
            "/run",
            "/run/krishiv",
            "/run/krishiv/identity",
            "volumes",
            "/volumes/../run/krishiv",
        ] {
            assert_eq!(
                at("/data/v", target),
                Err(SpecProblem::Mount(target.into())),
                "{target}"
            );
        }
        assert!(at("data", "/volumes/v").is_err());
        assert!(at("/data/../etc", "/volumes/v").is_err());
        let mut twice = session();
        twice.mounts.push(twice.mounts[0].clone());
        assert!(matches!(twice.validate(), Err(SpecProblem::Mount(_))));
    }

    #[test]
    fn a_host_is_written_as_its_name_and_perhaps_a_port() {
        assert_eq!(
            AllowedHost::parse("pypi.org"),
            Some(AllowedHost::web("pypi.org"))
        );
        assert_eq!(
            AllowedHost::parse("db.example:5432"),
            Some(AllowedHost {
                name: "db.example".to_owned(),
                port: Some(5432),
            })
        );
        for bad in [
            "",
            "*.pypi.org",
            "PyPI.org",
            "https://pypi.org",
            "pypi.org/simple",
            "pypi.org:",
            "pypi.org:0",
            "pypi.org:+443",
            "pypi.org:65536",
            "pypi.org:443:1",
            "10.0.0.1",
            "10.0.0.1:443",
            "::1",
        ] {
            assert_eq!(AllowedHost::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_exact_host_names_and_ranges_are_taken() {
        for good in [
            "pypi.org",
            "files.pythonhosted.org",
            "a-1.example",
            "localhost",
            "3.pool.ntp.org",
        ] {
            assert!(is_host_name(good), "{good}");
        }
        let long = format!("{}.org", "a".repeat(64));
        for bad in [
            "",
            ".",
            "*.pypi.org",
            "PyPI.org",
            "pypi.org.",
            "pypi.org:443",
            "10.0.0.1",
            "2130706433",
            "0x7f000001",
            "127.0.0.0x1",
            "::1",
            "-a.org",
            "a-.org",
            "a..b",
            "a/b",
            "a_b.org",
            "é.org",
            "a\0.org",
            &long,
        ] {
            let mut spec = session();
            spec.egress = Egress::Allowlist([AllowedHost::web(bad)].into());
            assert_eq!(spec.validate(), Err(SpecProblem::Host(bad.into())));
        }
        for (port, checked) in [
            (Some(8443), Ok(())),
            (Some(0), Err(SpecProblem::HostPort("git.org".into()))),
        ] {
            let mut spec = session();
            let host = AllowedHost {
                port,
                ..AllowedHost::web("git.org")
            };
            spec.egress = Egress::Allowlist([host].into());
            assert_eq!(spec.validate(), checked);
        }
        for (good, prefix) in [
            ("0.0.0.0", 0),
            ("10.0.0.0", 8),
            ("10.1.2.3", 32),
            ("::", 0),
            ("::1", 128),
        ] {
            assert!(range(good, prefix).is_exact(), "{good}/{prefix}");
        }
        for (bad, prefix) in [
            ("10.0.0.1", 8),
            ("10.0.0.0", 33),
            ("fc00::1", 7),
            ("::", 129),
        ] {
            assert!(!range(bad, prefix).is_exact(), "{bad}/{prefix}");
        }
    }

    #[test]
    fn an_endpoint_has_a_host_a_port_and_a_name_of_its_own() {
        let with = |change: fn(&mut SandboxSpec)| {
            let mut spec = session();
            change(&mut spec);
            spec.validate()
        };
        for host in ["", "a b", "router:443", "HOST", "10.0.0.256"] {
            let mut spec = session();
            spec.in_cell_endpoints[0].host = host.into();
            assert_eq!(spec.validate(), Err(SpecProblem::Host(host.into())));
        }
        for host in ["127.0.0.1", "::1", "router.krishiv.svc"] {
            let mut spec = session();
            spec.in_cell_endpoints[0].host = host.into();
            assert_eq!(spec.validate(), Ok(()), "{host}");
        }
        let name = session().in_cell_endpoints[0].name.clone();
        assert_eq!(
            with(|s| s.in_cell_endpoints[0].port = 0),
            Err(SpecProblem::Endpoint(name.clone()))
        );
        assert_eq!(
            with(|s| {
                let mut twice = s.in_cell_endpoints[0].clone();
                twice.port = 1;
                s.in_cell_endpoints.push(twice);
            }),
            Err(SpecProblem::Endpoint(name))
        );
    }

    #[test]
    fn a_limit_is_no_finer_than_its_row() {
        let mut spec = session();
        spec.idle_limit = Some(Duration::from_millis(1500));
        assert_eq!(spec.validate(), Err(SpecProblem::Precision));
        let mut spec = session();
        spec.hard_limit_at = Timestamp::from_nanosecond(1_001).unwrap_or_default();
        assert_eq!(spec.validate(), Err(SpecProblem::Precision));
        spec.hard_limit_at = Timestamp::from_nanosecond(1_000).unwrap_or_default();
        assert_eq!(spec.validate(), Ok(()));
    }

    #[test]
    fn every_field_but_the_credential_changes_the_hash() {
        let changes: Vec<(&str, Change)> = vec![
            ("id", |s| s.id = SandboxId::from_uuid(Uuid::from_u128(9))),
            ("org", |s| s.org = OrgId::from_uuid(Uuid::from_u128(9))),
            ("workspace", |s| {
                s.workspace = WorkspaceId::from_uuid(Uuid::from_u128(9));
            }),
            ("install", |s| s.install = InstallId(Uuid::from_u128(9))),
            ("profile", |s| s.profile = Profile::Task),
            ("image", |s| s.image = Image::Host),
            ("image digest", |s| {
                s.image = Image::Pinned {
                    reference: "registry/python".into(),
                    digest: digest('b'),
                };
            }),
            ("cpu", |s| s.size.cpu_millis += 1),
            ("memory", |s| s.size.memory_bytes += 1),
            ("disk", |s| s.size.disk_bytes += 1),
            ("no command arguments", |s| s.command = Some(Vec::new())),
            ("command", |s| s.command = Some(vec!["ab".into()])),
            ("manager files", |s| s.manager_files = true),
            ("command split", |s| {
                s.command = Some(vec!["a".into(), "b".into()]);
            }),
            ("env", |s| {
                s.env.insert("LANG".into(), "C".into());
            }),
            ("env moved", |s| {
                s.env = BTreeMap::from([("LANGC".into(), ".UTF-8".into())]);
            }),
            ("no mounts", |s| s.mounts.clear()),
            ("mount source", |s| {
                s.mounts[0].source = MountSource::Volume("/data/volumes/v1".into());
            }),
            ("mount target", |s| {
                s.mounts[0].target = "/volumes/v2".into()
            }),
            ("mount written", |s| s.mounts[0].read_only = false),
            ("deny all", |s| s.egress = Egress::DenyAll),
            ("no hosts", |s| {
                s.egress = Egress::Allowlist(BTreeSet::new())
            }),
            ("a host", |s| {
                s.egress = Egress::Allowlist([AllowedHost::web("git.org")].into());
            }),
            ("a host's port", |s| {
                let mut host = AllowedHost::web("git.org");
                host.port = Some(443);
                s.egress = Egress::Allowlist([host].into());
            }),
            ("ranges", |s| s.egress = Egress::OpenMinus(Vec::new())),
            ("range prefix", |s| {
                s.egress = Egress::OpenMinus(vec![range("10.0.0.0", 9), range("fc00::", 7)]);
            }),
            ("endpoint name", |s| {
                s.in_cell_endpoints[0].name = "x".into()
            }),
            ("endpoint host", |s| {
                s.in_cell_endpoints[0].host = "x".into()
            }),
            ("endpoint port", |s| s.in_cell_endpoints[0].port = 1),
            ("ingress", |s| s.ingress_from = None),
            ("idle limit", |s| s.idle_limit = None),
            ("hard limit", |s| s.hard_limit_at = Timestamp::MAX),
            ("local user", |s| s.local_user = Some(20_002)),
            ("no local user", |s| s.local_user = None),
        ];
        let mut seen = HashMap::from([(session().hash(), "unchanged")]);
        for (name, change) in changes {
            let mut spec = session();
            change(&mut spec);
            let hash = spec.hash();
            assert_eq!(hash, spec.clone().hash());
            assert_eq!(seen.insert(hash, name), None, "{name}");
        }
        let other = SandboxSpec {
            bootstrap: BootstrapCredential::new("another".into()),
            ..session()
        };
        assert_eq!(other.hash(), session().hash());
    }

    /// A backend compares a new hash with the label of a sandbox an older `platformd` made: the value is fixed.
    #[test]
    fn the_hash_is_pinned() {
        assert_eq!(
            session().hash().as_str(),
            "be4bd7b4490f107a7c00e68cf3bf5c90b0f840c1d3f27edf42a3f3c78ad99251"
        );
    }

    #[test]
    fn a_spec_never_prints_its_credential() {
        let shown = format!("{:?}", session());
        assert!(!shown.contains("hidden-bootstrap"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }
}
