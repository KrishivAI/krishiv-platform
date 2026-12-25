// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox manager in `platformd`, over the `local-process` backend: its settings ([`LocalSandboxSettings`]) and
//! its run ([`run`]).
//!
//! **Only for an install of one person.** A `local-process` sandbox runs as the user `platformd` runs as, with no wall
//! between the sandboxes of two people. So the settings are refused until [`SINGLE_PERSON`] says `true`: whoever
//! installs the platform says that it is one trust domain, and nothing guesses it.
//!
//! The manager starts once `init` has recorded the install, without a restart. Its control key is kept beside the
//! install authority.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::sandbox_key::SandboxControlKey;
use krishiv_platform_sandbox_backend::{InCellEndpoint, InstallId, InstallKind, IpRange, Policy};
use krishiv_platform_sandbox_local::{KIND, LocalConfig, LocalSandboxes};
use krishiv_platform_sandboxes::agents::ControlChannels;
use krishiv_platform_sandboxes::credential::ControlKey;
use krishiv_platform_sandboxes::identity::{IdentityConfig, IdentityMaker, Service, Tokens};
use krishiv_platform_sandboxes::manager::{Config, Manager, Parts};
use krishiv_platform_store::Store;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_types::clock::Clock;
use krishiv_sandbox_protocol::ServiceKind;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::compute_loop::{WAIT_INSTALL, boolean};
use crate::install_authority::InstallAuthority;
use crate::log_text::error_text;
use crate::sandbox_seams::{OwnerRights, SignerTokens, StoredSettings};
use crate::serve::{ServeError, log};

/// The sandbox agent, `krishiv-sandboxd`; set, the sandboxes run as processes of this host.
pub const LOCAL_AGENT: &str = "KRISHIV_SANDBOXES_LOCAL_AGENT";
/// The agent's file helper, `krishiv-sandbox-files` (required with the agent).
pub const LOCAL_HELPER: &str = "KRISHIV_SANDBOXES_LOCAL_HELPER";
/// The log writer, `krishiv-logwriter` (required with the agent).
pub const LOCAL_LOG_WRITER: &str = "KRISHIV_SANDBOXES_LOCAL_LOG_WRITER";
/// The directory of the sandboxes, an absolute and short path (required with the agent).
pub const LOCAL_ROOT: &str = "KRISHIV_SANDBOXES_LOCAL_ROOT";
/// The cgroup v2 directory delegated to `platformd`; unset: the limits of a sandbox are not enforced by one.
pub const LOCAL_CGROUP: &str = "KRISHIV_SANDBOXES_LOCAL_CGROUP";
/// What else user code may read and run, as a list of paths separated by `:`, such as a Python outside `/usr`.
pub const LOCAL_RUNTIMES: &str = "KRISHIV_SANDBOXES_LOCAL_RUNTIMES";
/// The loopback port of the Spark Connect listener (required with the agent).
pub const LOCAL_CONNECT_PORT: &str = "KRISHIV_SANDBOXES_LOCAL_CONNECT_PORT";
/// The loopback port of the Flight SQL listener; unset: sandboxes are told of none.
pub const LOCAL_FLIGHT_SQL_PORT: &str = "KRISHIV_SANDBOXES_LOCAL_FLIGHT_SQL_PORT";
/// `true` when one person uses this install. `local-process` sandboxes are refused without it.
pub const SINGLE_PERSON: &str = "KRISHIV_SANDBOXES_SINGLE_PERSON";

/// The address ranges no sandbox reaches through an open network: this host, private and shared networks, link-local
/// addresses (the metadata services of clouds among them), multicast and what is reserved.
const PRIVATE_RANGES: [IpRange; 13] = [
    v4(0, 0, 8),
    v4(10, 0, 8),
    v4(100, 64, 10),
    v4(127, 0, 8),
    v4(169, 254, 16),
    v4(172, 16, 12),
    v4(192, 168, 16),
    // Multicast and, after it, everything reserved.
    v4(224, 0, 3),
    // `::` and `::1`.
    v6(0, 127),
    // IPv4 addresses behind NAT64, which would lead around the ranges above.
    IpRange {
        network: IpAddr::V6(Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0)),
        prefix: 96,
    },
    v6(0xfc00, 7),
    v6(0xfe80, 10),
    v6(0xff00, 8),
];

const fn v4(first: u8, second: u8, prefix: u8) -> IpRange {
    IpRange {
        network: IpAddr::V4(Ipv4Addr::new(first, second, 0, 0)),
        prefix,
    }
}

const fn v6(first: u16, prefix: u8) -> IpRange {
    IpRange {
        network: IpAddr::V6(Ipv6Addr::new(first, 0, 0, 0, 0, 0, 0, 0)),
        prefix,
    }
}

/// The settings of `local-process` sandboxes ([`LOCAL_AGENT`] and the rest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSandboxSettings {
    /// The agent.
    pub agent: PathBuf,
    /// The agent's file helper.
    pub helper: PathBuf,
    /// The log writer.
    pub log_writer: PathBuf,
    /// The directory of the sandboxes.
    pub root: PathBuf,
    /// The delegated cgroup, if there is one.
    pub cgroup: Option<PathBuf>,
    /// What else user code may read and run.
    pub runtimes: Vec<PathBuf>,
    /// The loopback port of Spark Connect.
    pub connect_port: u16,
    /// The loopback port of Flight SQL, if sandboxes are told of it.
    pub flight_sql_port: Option<u16>,
}

impl LocalSandboxSettings {
    /// The settings through `var`; `None` when [`LOCAL_AGENT`] is unset or empty.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing or malformed, and when [`SINGLE_PERSON`] is not
    /// `true`.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let set = |name: &str| var(name).filter(|v| !v.is_empty());
        let Some(agent) = set(LOCAL_AGENT) else {
            return Ok(None);
        };
        let required = |name: &str| {
            set(name).ok_or_else(|| {
                ServeError::Config(format!("{name} is not set (required with {LOCAL_AGENT})"))
            })
        };
        let single = set(SINGLE_PERSON)
            .map(|text| boolean(SINGLE_PERSON, &text))
            .transpose()?;
        if single != Some(true) {
            return Err(ServeError::Config(format!(
                "{LOCAL_AGENT} needs {SINGLE_PERSON}=true: sandboxes that are processes of this host keep nothing \
                 of one person from another, so only an install one person uses may have them"
            )));
        }
        Ok(Some(Self {
            agent: agent.into(),
            helper: required(LOCAL_HELPER)?.into(),
            log_writer: required(LOCAL_LOG_WRITER)?.into(),
            root: required(LOCAL_ROOT)?.into(),
            cgroup: set(LOCAL_CGROUP).map(PathBuf::from),
            runtimes: set(LOCAL_RUNTIMES)
                .map(|list| {
                    std::env::split_paths(&list)
                        .filter(|path| !path.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            connect_port: port(LOCAL_CONNECT_PORT, &required(LOCAL_CONNECT_PORT)?)?,
            flight_sql_port: set(LOCAL_FLIGHT_SQL_PORT)
                .map(|text| port(LOCAL_FLIGHT_SQL_PORT, &text))
                .transpose()?,
        }))
    }

    /// What a sandbox is told of: listeners on the loopback of this host, which a `local-process` sandbox shares.
    fn services(&self) -> Vec<Service> {
        let on_loopback = |kind, name: &str, port, scheme| Service {
            kind,
            at: InCellEndpoint {
                name: name.to_owned(),
                host: Ipv4Addr::LOCALHOST.to_string(),
                port,
            },
            scheme,
            rest: "",
        };
        let connect = on_loopback(ServiceKind::Connect, "connect", self.connect_port, "sc");
        let flight_sql = self
            .flight_sql_port
            .map(|port| on_loopback(ServiceKind::FlightSql, "flight-sql", port, "grpc"));
        std::iter::once(connect).chain(flight_sql).collect()
    }

    fn backend(&self, install: InstallId) -> LocalConfig {
        LocalConfig {
            root: self.root.clone(),
            install,
            agent: self.agent.clone(),
            helper: self.helper.clone(),
            log_writer: self.log_writer.clone(),
            cgroup: self.cgroup.clone(),
            runtimes: self.runtimes.clone(),
        }
    }
}

/// The port in `text`, the value of the variable `name`.
pub(crate) fn port(name: &str, text: &str) -> Result<u16, ServeError> {
    text.parse()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| ServeError::Config(format!("{name}: `{text}` is not a port")))
}

/// What the manager is made of besides its settings.
#[derive(Debug, Clone)]
pub struct Deps {
    /// The database.
    pub store: Store,
    /// The install authority, beside which the control key is kept.
    pub authority: Arc<InstallAuthority>,
    /// What signs the workspace tokens of sandboxes.
    pub tokens: Arc<dyn Tokens>,
    /// The time.
    pub clock: Arc<dyn Clock>,
    /// The process's metrics.
    pub metrics: Arc<Metrics>,
}

/// The task of the manager: [`run`] until `stop`, or only the wait for `stop` without settings or an authority.
pub(crate) fn spawn(
    setup: Option<(LocalSandboxSettings, Arc<dyn Clock>)>,
    authority: Option<Arc<InstallAuthority>>,
    store: Store,
    signer: TokenSignerSlot,
    metrics: Arc<Metrics>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    let setup = match (setup, authority) {
        (Some((settings, clock)), Some(authority)) => Some((
            Deps {
                store,
                authority,
                tokens: Arc::new(SignerTokens(signer)),
                clock,
                metrics,
            },
            settings,
        )),
        (Some(_), None) => {
            log("sandbox_manager", "not started: no install authority");
            None
        }
        (None, _) => None,
    };
    tokio::spawn(async move {
        match setup {
            Some((deps, settings)) => run(deps, settings, stop).await,
            None => stop.await,
        }
    })
}

/// Runs the sandbox manager until `stop` resolves. Before `init`, and after a start that failed, it tries again every
/// [`WAIT_INSTALL`].
pub async fn run(deps: Deps, settings: LocalSandboxSettings, stop: impl Future<Output = ()>) {
    tokio::pin!(stop);
    let manager = loop {
        match start(&deps, &settings).await {
            Ok(Some(manager)) => break manager,
            Ok(None) => {}
            Err(e) => log("sandbox_manager_failed", &e),
        }
        tokio::select! {
            () = &mut stop => return,
            () = tokio::time::sleep(WAIT_INSTALL) => {}
        }
    };
    log("sandbox_manager", &format!("started over {KIND}"));
    manager.run(stop).await;
}

/// The manager, or `None` before `init`.
async fn start(deps: &Deps, settings: &LocalSandboxSettings) -> Result<Option<Manager>, String> {
    let Some(certificate) = deps
        .authority
        .manager_certificate()
        .await
        .map_err(|e| error_text(&e))?
    else {
        return Ok(None);
    };
    let authority = certificate.authority();
    let install = Uuid::parse_str(authority.install())
        .map(InstallId)
        .map_err(|_| "the install authority's install is not an id".to_owned())?;
    let (dir, local) = (
        deps.authority.dir().to_path_buf(),
        settings.backend(install),
    );
    let (key, made, backend) = tokio::task::spawn_blocking(move || {
        let (key, made) = SandboxControlKey::load_or_create(&dir, SystemTime::now())
            .map_err(|e| format!("the sandbox control key: {e}"))?;
        let backend =
            LocalSandboxes::open(local).map_err(|e| format!("the {KIND} backend: {e}"))?;
        Ok::<_, String>((key, made, backend))
    })
    .await
    .map_err(|e| format!("the {KIND} backend: {e}"))??;
    if made {
        log("sandbox_control_key", &format!("made key {}", key.id()));
    }
    let services = settings.services();
    let endpoints = services.iter().map(|service| service.at.clone()).collect();
    let identities = IdentityMaker::new(
        Arc::new(OwnerRights::new(&deps.store)),
        Arc::clone(&deps.tokens),
        IdentityConfig {
            services,
            git_services: Vec::new(),
            trust: authority.root_pem().into(),
            without_hosts_file: vec![KIND.to_owned()],
        },
    );
    Ok(Some(Manager::new(Parts {
        store: deps.store.clone(),
        backends: vec![Arc::new(backend)],
        // The agents of this backend listen on sockets in directories of their own, so no certificate is shown.
        agents: Arc::new(ControlChannels::new(ControlKey::new(key.key()), None)),
        identities: Arc::new(identities),
        settings: Arc::new(StoredSettings::new(deps.store.clone())),
        clock: Arc::clone(&deps.clock),
        metrics: Arc::clone(&deps.metrics),
        control_key: ControlKey::new(key.key()),
        control_key_id: key.id(),
        config: Config {
            install,
            policy: Policy::new(InstallKind::SinglePerson, None),
            private_ranges: PRIVATE_RANGES.to_vec(),
            endpoints,
            git_endpoints: Vec::new(),
            default_image: None,
        },
    })))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use jiff::Timestamp;
    use krishiv_platform_api::sandboxes::RequestedBy;
    use krishiv_platform_sandboxes::identity::WorkspaceToken;
    use krishiv_platform_sandboxes::row::Row;
    use krishiv_platform_sandboxes::seams::{IdentityError, SeamFuture};
    use krishiv_platform_store::install::init_identity;
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::clock::SystemClock;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const FULL: [(&str, &str); 6] = [
        (LOCAL_AGENT, "/opt/krishiv/krishiv-sandboxd"),
        (LOCAL_HELPER, "/opt/krishiv/krishiv-sandbox-files"),
        (LOCAL_LOG_WRITER, "/opt/krishiv/krishiv-logwriter"),
        (LOCAL_ROOT, "/run/krishiv/sbx"),
        (LOCAL_CONNECT_PORT, "15002"),
        (SINGLE_PERSON, "true"),
    ];

    /// The full settings with `changes` over them. An empty value counts as unset.
    fn read(changes: &[(&str, &str)]) -> Result<Option<LocalSandboxSettings>, String> {
        let map: HashMap<String, String> = FULL
            .iter()
            .chain(changes)
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        LocalSandboxSettings::from_vars(&|name: &str| map.get(name).cloned())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn without_the_agent_there_are_no_sandboxes_and_with_it_the_rest_is_required() {
        assert_eq!(read(&[(LOCAL_AGENT, "")]), Ok(None));
        for name in [
            LOCAL_HELPER,
            LOCAL_LOG_WRITER,
            LOCAL_ROOT,
            LOCAL_CONNECT_PORT,
        ] {
            let refused = read(&[(name, "")]).err().unwrap_or_default();
            assert!(refused.contains(name), "{name}: {refused}");
        }
        for (name, text) in [
            (LOCAL_CONNECT_PORT, "0"),
            (LOCAL_CONNECT_PORT, "65536"),
            (LOCAL_FLIGHT_SQL_PORT, "grpc"),
        ] {
            let refused = read(&[(name, text)]).err().unwrap_or_default();
            assert!(refused.contains(name), "{name}={text}: {refused}");
        }
    }

    #[test]
    fn an_install_that_does_not_say_it_is_one_persons_is_refused() {
        for text in ["", "false", "yes", "1"] {
            let refused = read(&[(SINGLE_PERSON, text)]).err().unwrap_or_default();
            assert!(refused.contains(SINGLE_PERSON), "`{text}`: {refused}");
        }
    }

    #[test]
    fn a_sandbox_is_told_of_the_loopback_listeners() -> Result<(), String> {
        let settings = read(&[
            (LOCAL_FLIGHT_SQL_PORT, "15003"),
            (LOCAL_RUNTIMES, "/opt/python::/opt/node"),
        ])?
        .ok_or("no settings")?;
        assert_eq!(
            settings.runtimes,
            [PathBuf::from("/opt/python"), PathBuf::from("/opt/node")],
            "an empty entry is the working directory of nobody"
        );
        let told: Vec<_> = settings
            .services()
            .into_iter()
            .map(|s| {
                (
                    s.kind,
                    format!("{}://{}:{}", s.scheme, s.at.host, s.at.port),
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                (ServiceKind::Connect, "sc://127.0.0.1:15002".to_owned()),
                (ServiceKind::FlightSql, "grpc://127.0.0.1:15003".to_owned()),
            ]
        );
        let connect_only = read(&[])?.ok_or("no settings")?;
        assert_eq!(connect_only.services().len(), 1);
        Ok(())
    }

    #[derive(Debug)]
    struct NoTokens;

    impl Tokens for NoTokens {
        fn workspace_token<'a>(
            &'a self,
            _sandbox: &'a Row,
            _by: &'a RequestedBy,
            _now: Timestamp,
        ) -> SeamFuture<'a, WorkspaceToken, IdentityError> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn the_manager_starts_once_the_install_is_recorded() -> TestResult {
        let db = TestDb::new().await?;
        // A test directory with a fresh UUID in its name.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let base = std::env::temp_dir().join(format!("sbx-{}", Uuid::now_v7().simple()));
        tokio::fs::create_dir(&base).await?;
        let dir = base.join("authority");
        let metrics = Arc::new(Metrics::new());
        let deps = Deps {
            store: db.store.clone(),
            authority: Arc::new(InstallAuthority::new(
                db.store.clone(),
                dir.clone(),
                Arc::clone(&metrics),
            )),
            tokens: Arc::new(NoTokens),
            clock: Arc::new(SystemClock),
            metrics,
        };
        let mut settings = read(&[])?.ok_or("no settings")?;
        assert!(start(&deps, &settings).await?.is_none());
        assert!(
            !tokio::fs::try_exists(&dir).await?,
            "an install that is not there has no key"
        );
        let stopped = run(deps.clone(), settings.clone(), std::future::ready(()));
        tokio::time::timeout(WAIT_INSTALL, stopped).await?;

        let mut tx = db.store.cross_organization().await?;
        init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        tx.commit().await?;
        // Nothing of this test is looked for where an install has its programs.
        settings.agent = base.join("agent");
        settings.helper = base.join("helper");
        settings.log_writer = base.join("log-writer");
        settings.root = base.join("sbx");
        let refused = start(&deps, &settings).await.err().unwrap_or_default();
        assert!(
            refused.contains(&*base.join("agent").to_string_lossy()),
            "a program that is not there is named: {refused}"
        );

        // Any program will do: the backend starts none before there is a sandbox.
        let program = PathBuf::from("/bin/sh");
        settings.agent = program.clone();
        settings.helper = program.clone();
        settings.log_writer = program;
        assert!(start(&deps, &settings).await?.is_some());
        tokio::fs::remove_dir_all(&base).await?;
        Ok(())
    }
}
