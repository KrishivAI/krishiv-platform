// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The container of the egress proxy: one for all sandboxes of an install.
//!
//! The proxy is a member of every sandbox network with a way out, and the only one besides the
//! sandbox. It reads what it has to do from `wanted.json` in its own folder and says in `applied.json`
//! what it did. The wanted list is kept in that folder only, so it outlives platformd; if the container
//! is lost while platformd is down, `create` with the same spec opens the sandbox's way out again.
//!
//! Order: a sandbox's rules are gone from `applied.json` before its network is removed. The next
//! network may get the same addresses, and must not meet the rules of the last one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read as _};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use krishiv_platform_egress::PROXY_PORT;
use krishiv_platform_egress::state_dir::{APPLIED, WANTED};
use krishiv_platform_egress::wanted::{Applied, Attachment, Forward, Host, Policy, Wanted};
use krishiv_platform_sandbox_backend::{Egress, SandboxError, SandboxSpec, label};
use krishiv_sandbox_protocol::SandboxUser;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tokio::time::{Instant, sleep};

use crate::engine::{
    ContainerInfo, ContainerMount, ContainerSpec, ContainerStatus, Engine, EngineError, HostName,
    MountKind, NetworkSpec, Purpose,
};
use crate::{EgressProxy, engine_error, foreign, invalid, start, unavailable};

/// The user of the proxy in its container.
pub(crate) const USER: u32 = 65_532;
/// The name by which a sandbox reaches the proxy.
pub(crate) const HOST: &str = "krishiv-proxy";
/// How often the rules are confirmed while sandboxes are open.
pub(crate) const RENEW: Duration = Duration::from_secs(60);

const NAME: &str = "krishiv-egress-proxy";
const NETWORK: &str = "krishiv-roles";
/// What the container was made from; another value makes it anew.
const MADE_FROM: &str = "krishiv.ai/egress-proxy";
const FOLDER: &str = "/run/krishiv";
const STATE: &str = "/run/krishiv/state";
const LARGEST: usize = 16 << 20;
const MEMORY: u64 = 512 << 20;
const CPU_MILLIS: u32 = 1_000;
const TMP: u64 = 16 << 20;
/// How long the proxy may take to do what is wanted, and how often it is asked.
const ANSWER: Duration = Duration::from_secs(10);
const ASK: Duration = Duration::from_millis(100);

/// The proxy's container and what it has to do.
#[derive(Debug)]
pub(crate) struct Keeper {
    config: EgressProxy,
    install: String,
    held: Mutex<Held>,
}

#[derive(Debug, Default)]
struct Held {
    wanted: Wanted,
    /// `wanted` was read from the container.
    loaded: bool,
    /// The container has `wanted` as it is here.
    written: bool,
    /// The proxy said that it did `wanted`.
    confirmed: bool,
}

impl Held {
    fn changed(&mut self) {
        self.written = false;
        self.confirmed = false;
    }
}

impl Keeper {
    pub(crate) fn new(config: EgressProxy, install: String) -> Self {
        Self {
            config,
            install,
            held: Mutex::default(),
        }
    }

    /// Makes the proxy a member of the sandbox network `network` and returns its address there.
    pub(crate) async fn join<E: Engine>(
        &self,
        engine: &E,
        network: &str,
    ) -> Result<IpAddr, SandboxError> {
        let mut held = self.held.lock().await;
        let found = self.ensure(engine, &mut held).await?;
        if let Some(address) = found.address_in(network) {
            return Ok(address);
        }
        // Always the first address after the gateway's. One that the engine picks may be another after a new start, and
        // a sandbox keeps the one it was told.
        let address = engine
            .network(network)
            .await
            .map_err(|e| engine_error(&e))?
            .and_then(|network| after(network.gateway?))
            .ok_or_else(|| unavailable("the sandbox's network has no address for the proxy"))?;
        engine
            .connect(network, NAME, address)
            .await
            .map_err(|e| engine_error(&e))?;
        self.look(engine)
            .await?
            .and_then(|found| found.address_in(network))
            .ok_or_else(|| unavailable("the egress proxy has no address in the sandbox's network"))
    }

    /// Opens the way out of sandbox `id` and returns when the proxy has done it.
    pub(crate) async fn open<E: Engine>(
        &self,
        engine: &E,
        id: &str,
        attachment: Attachment,
    ) -> Result<(), SandboxError> {
        {
            let mut held = self.held.lock().await;
            self.ensure(engine, &mut held).await?;
            if held.wanted.sandboxes.get(id) != Some(&attachment) {
                held.wanted.sandboxes.insert(id.to_owned(), attachment);
                held.changed();
            }
        }
        let end = Instant::now() + ANSWER;
        loop {
            let applied = self.step(engine, &mut *self.held.lock().await).await?;
            let failed = match applied {
                Some(applied) if applied.open.contains(id) => return Ok(()),
                Some(applied) => applied.failed.get(id).cloned(),
                None => None,
            };
            if Instant::now() >= end {
                return Err(unavailable(match failed {
                    Some(reason) => {
                        format!("the egress proxy does not serve the sandbox: {reason}")
                    }
                    None => "the egress proxy does not answer".to_owned(),
                }));
            }
            sleep(ASK).await;
        }
    }

    /// Closes the way out of sandbox `id` and takes the proxy out of its network. The network may be
    /// removed after this, and not before.
    pub(crate) async fn leave<E: Engine>(&self, engine: &E, id: &str) -> Result<(), SandboxError> {
        let end = Instant::now() + ANSWER;
        loop {
            let mut held = self.held.lock().await;
            self.load(engine, &mut held).await?;
            if held.wanted.sandboxes.remove(id).is_some() {
                held.changed();
            }
            if held.confirmed {
                break;
            }
            // A proxy that does not run has nothing open, and after its start it refuses the list of
            // the run before.
            let running = self
                .look(engine)
                .await?
                .is_some_and(|found| found.status == ContainerStatus::Running);
            if !running {
                break;
            }
            if let Some(applied) = self.step(engine, &mut held).await?
                && !applied.open.contains(id)
            {
                break;
            }
            drop(held);
            if Instant::now() >= end {
                return Err(unavailable(
                    "the egress proxy does not confirm that the sandbox's way out is closed",
                ));
            }
            sleep(ASK).await;
        }
        engine
            .disconnect(&network_of(id), NAME)
            .await
            .map_err(|e| engine_error(&e))
    }

    /// Confirms the rules, and starts the proxy again if it is gone. The proxy warns in its log when
    /// nobody does this for some minutes.
    pub(crate) async fn renew<E: Engine>(&self, engine: &E) -> Result<(), SandboxError> {
        let mut held = self.held.lock().await;
        self.load(engine, &mut held).await?;
        if held.wanted.sandboxes.is_empty() {
            return Ok(());
        }
        self.ensure(engine, &mut held).await?;
        if self.step(engine, &mut held).await?.is_some() {
            // The same text with a new time.
            self.write(engine, &held.wanted).await?;
        }
        Ok(())
    }

    /// One look at the proxy's answer: `Some` when it is the answer to what is wanted now. Otherwise the
    /// wanted list is written if the proxy, or this run of it, does not have it.
    async fn step<E: Engine>(
        &self,
        engine: &E,
        held: &mut Held,
    ) -> Result<Option<Applied>, SandboxError> {
        let Some(applied) = read::<E, Applied>(engine, APPLIED).await? else {
            return Ok(None);
        };
        if held.written && applied.run == held.wanted.run {
            held.confirmed = applied.version == held.wanted.version;
            return Ok(held.confirmed.then_some(applied));
        }
        held.changed();
        held.wanted.run = applied.run;
        // Above the proxy's own too: it takes no older list, and ours may have been lost.
        held.wanted.version = held.wanted.version.max(applied.version) + 1;
        self.write(engine, &held.wanted).await?;
        held.written = true;
        Ok(None)
    }

    async fn write<E: Engine>(&self, engine: &E, wanted: &Wanted) -> Result<(), SandboxError> {
        let archive = serde_json::to_vec(wanted)
            .map_err(io::Error::other)
            .and_then(|text| archive(WANTED, tar::EntryType::Regular, 0o600, &text))
            .map_err(|e| unavailable(format!("the egress proxy's list is not written: {e}")))?;
        engine
            .upload(NAME, STATE, archive)
            .await
            .map_err(|e| engine_error(&e))
    }

    /// Reads the list that an earlier platformd left in the container.
    async fn load<E: Engine>(&self, engine: &E, held: &mut Held) -> Result<(), SandboxError> {
        if held.loaded {
            return Ok(());
        }
        let mut wanted = match self.look(engine).await? {
            Some(_) => read::<E, Wanted>(engine, WANTED).await?.unwrap_or_default(),
            None => Wanted::default(),
        };
        let mut gone = Vec::new();
        for id in wanted.sandboxes.keys() {
            let network = engine.network(&network_of(id)).await;
            if network.map_err(|e| engine_error(&e))?.is_none() {
                gone.push(id.clone());
            }
        }
        for id in gone {
            wanted.sandboxes.remove(&id);
        }
        wanted.closed.clone_from(&self.config.closed);
        *held = Held {
            wanted,
            loaded: true,
            written: false,
            confirmed: false,
        };
        Ok(())
    }

    async fn look<E: Engine>(&self, engine: &E) -> Result<Option<ContainerInfo>, SandboxError> {
        let found = engine.container(NAME).await.map_err(|e| engine_error(&e))?;
        if let Some(found) = &found {
            self.own(&found.labels)?;
        }
        Ok(found)
    }

    /// The running proxy: started or made if it is not there.
    async fn ensure<E: Engine>(
        &self,
        engine: &E,
        held: &mut Held,
    ) -> Result<ContainerInfo, SandboxError> {
        self.load(engine, held).await?;
        let found = self.look(engine).await?;
        let usable = found.filter(|found| {
            // One that was never started may lack its folder or a network.
            found.status != ContainerStatus::Created
                && found.labels.get(MADE_FROM) == Some(&self.made_from())
        });
        match usable {
            Some(found) if found.status == ContainerStatus::Running => return Ok(found),
            // One that cannot start again, for one because a network of its was removed, is made again.
            Some(_) if engine.start(NAME).await.is_ok() => {}
            _ => self.make(engine, &mut held.wanted).await?,
        }
        held.changed();
        self.look(engine)
            .await?
            .filter(|found| found.status == ContainerStatus::Running)
            .ok_or_else(|| unavailable("the egress proxy ended at its start"))
    }

    async fn make<E: Engine>(&self, engine: &E, wanted: &mut Wanted) -> Result<(), SandboxError> {
        let image = engine
            .image(&self.config.image.reference, &self.config.image.digest)
            .await
            .map_err(|e| engine_error(&e))?
            .ok_or_else(|| unavailable("the egress proxy's image is not on this machine"))?;
        // Only now, so that a missing image leaves the old proxy at work.
        if self.look(engine).await?.is_some() {
            engine
                .remove_container(NAME)
                .await
                .map_err(|e| engine_error(&e))?;
        }
        self.roles_network(engine).await?;
        engine
            .create_container(&self.container(image))
            .await
            .map_err(|e| engine_error(&e))?;
        let folder = archive("state/", tar::EntryType::Directory, 0o700, &[])
            .map_err(|e| unavailable(format!("the egress proxy's folder is not written: {e}")))?;
        engine
            .upload(NAME, FOLDER, folder)
            .await
            .map_err(|e| engine_error(&e))?;
        // Every sandbox knows the proxy by its address, so it gets the same ones again. This is done
        // before the start: a proxy that runs is a member everywhere.
        let mut gone = Vec::new();
        for (id, attachment) in &wanted.sandboxes {
            match engine
                .connect(&network_of(id), NAME, attachment.listen)
                .await
            {
                Ok(()) => {}
                Err(EngineError::NotFound(_)) => gone.push(id.clone()),
                Err(e) => return Err(engine_error(&e)),
            }
        }
        for id in gone {
            wanted.sandboxes.remove(&id);
        }
        engine.start(NAME).await.map_err(|e| engine_error(&e))
    }

    async fn roles_network<E: Engine>(&self, engine: &E) -> Result<(), SandboxError> {
        let found = engine
            .network(NETWORK)
            .await
            .map_err(|e| engine_error(&e))?;
        if let Some(found) = found {
            return self.own(&found.labels);
        }
        engine
            .create_network(&NetworkSpec {
                name: NETWORK.to_owned(),
                internal: false,
                fixed_addresses: false,
                labels: BTreeMap::from([(label::INSTALL.to_owned(), self.install.clone())]),
            })
            .await
            .map_err(|e| engine_error(&e))
    }

    /// The container, with a label that tells what it was made from.
    fn container(&self, image: String) -> ContainerSpec {
        let mut spec = self.unlabelled(image);
        spec.labels.insert(MADE_FROM.to_owned(), self.made_from());
        spec
    }

    fn unlabelled(&self, image: String) -> ContainerSpec {
        ContainerSpec {
            name: NAME.to_owned(),
            image,
            argv: vec![
                self.config.program.display().to_string(),
                "--state".to_owned(),
                STATE.to_owned(),
            ],
            labels: BTreeMap::from([(label::INSTALL.to_owned(), self.install.clone())]),
            runtime: None,
            network: Some(NETWORK.to_owned()),
            // A forward may lead to a role on this machine; the rules for allowed hosts close it there.
            host_names: vec![HostName {
                name: "host.docker.internal".to_owned(),
                address: None,
            }],
            purpose: Purpose::Proxy,
            memory_bytes: MEMORY,
            cpu_millis: CPU_MILLIS,
            tmp_bytes: TMP,
            mounts: vec![ContainerMount {
                kind: MountKind::Anonymous { size: None },
                target: PathBuf::from(FOLDER),
                read_only: false,
            }],
        }
    }

    /// All of the container, its limits and host names too: a proxy that an older version made otherwise is made again.
    fn made_from(&self) -> String {
        let image = &self.config.image;
        let image = format!("{}@{}", image.reference, image.digest);
        format!("{:?}", self.unlabelled(image))
    }

    fn own(&self, labels: &BTreeMap<String, String>) -> Result<(), SandboxError> {
        if labels.get(label::INSTALL) == Some(&self.install) {
            Ok(())
        } else {
            Err(foreign(
                "the egress proxy on this machine belongs to another install",
            ))
        }
    }
}

/// The address after this one.
fn after(address: IpAddr) -> Option<IpAddr> {
    let IpAddr::V4(address) = address else {
        return None;
    };
    Some(Ipv4Addr::from(u32::from(address).checked_add(1)?).into())
}

fn network_of(id: &str) -> String {
    format!("{}{id}", start::PREFIX)
}

/// A file of the proxy's folder; `None` when it is not there or not whole.
async fn read<E: Engine, T: DeserializeOwned>(
    engine: &E,
    file: &str,
) -> Result<Option<T>, SandboxError> {
    let archive = engine
        .download(NAME, &format!("{STATE}/{file}"), LARGEST)
        .await
        .map_err(|e| engine_error(&e))?;
    Ok(archive
        .and_then(|archive| content(&archive).ok())
        .and_then(|text| serde_json::from_slice(&text).ok()))
}

fn content(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = tar::Archive::new(archive);
    let mut file = archive
        .entries()?
        .next()
        .ok_or(io::ErrorKind::UnexpectedEof)??;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    Ok(text)
}

fn archive(name: &str, kind: tar::EntryType, mode: u32, content: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = tar::Builder::new(Vec::new());
    let owner = SandboxUser {
        uid: USER,
        gid: USER,
    };
    start::add(&mut archive, name, kind, owner, mode, content)?;
    archive.into_inner()
}

/// Refuses a spec whose endpoints the proxy cannot offer.
pub(crate) fn check(spec: &SandboxSpec) -> Result<(), SandboxError> {
    let mut ports = BTreeSet::from([PROXY_PORT]);
    for endpoint in &spec.in_cell_endpoints {
        if endpoint.name == HOST {
            return Err(invalid(format!("the name {HOST} is the egress proxy's")));
        }
        if !ports.insert(endpoint.port) {
            return Err(invalid(format!(
                "port {} is used twice: every endpoint needs a port of its own, and {PROXY_PORT} is the egress proxy's",
                endpoint.port
            )));
        }
    }
    Ok(())
}

/// What the proxy has to do for a sandbox; `None` for one without a way out.
pub(crate) fn attachment(
    spec: &SandboxSpec,
    listen: IpAddr,
    sandbox: IpAddr,
) -> Option<Attachment> {
    let policy = match &spec.egress {
        Egress::DenyAll => return None,
        Egress::Allowlist(hosts) => Policy::Hosts(
            hosts
                .iter()
                .map(|host| Host {
                    name: host.name.to_ascii_lowercase(),
                    port: host.port,
                })
                .collect(),
        ),
        Egress::OpenMinus(ranges) => Policy::OpenMinus(
            ranges
                .iter()
                .map(|range| format!("{}/{}", range.network, range.prefix))
                .collect(),
        ),
    };
    let forwards = spec.in_cell_endpoints.iter().map(|endpoint| {
        let forward = Forward {
            name: endpoint.name.clone(),
            host: endpoint.host.clone(),
            port: endpoint.port,
        };
        (endpoint.port, forward)
    });
    Some(Attachment {
        listen,
        sandbox,
        policy,
        forwards: forwards.collect(),
    })
}

/// The variables that send a program's requests to the proxy, except those to the forwarded endpoints.
pub(crate) fn variables(spec: &SandboxSpec) -> BTreeMap<String, String> {
    let proxy = format!("http://{HOST}:{PROXY_PORT}");
    let direct = spec
        .in_cell_endpoints
        .iter()
        .map(|endpoint| endpoint.name.as_str())
        .chain(["localhost", "127.0.0.1"])
        .collect::<Vec<_>>()
        .join(",");
    let through =
        ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"].map(|name| (name, &proxy));
    let past = ["NO_PROXY", "no_proxy", "no_grpc_proxy"].map(|name| (name, &direct));
    through
        .into_iter()
        .chain(past)
        .map(|(name, value)| (name.to_owned(), value.clone()))
        .collect()
}
