// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Whether a sandbox reaches this machine's listeners, for an install of one person.
//!
//! Without the egress proxy a sandbox comes to `platformd` and the computes by the machine's own address on Docker's
//! bridge, and a firewall may drop that. A container dials the ports as a sandbox would, by a name that leads to the
//! machine. The backend never changes a firewall: the answer names the command that does.

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_sandbox_backend::{SandboxError, label};
use krishiv_platform_types::log::Cause;
use tokio::time::Instant;
use uuid::Uuid;

use crate::engine::{Engine, EngineError, HostName, NetworkSpec};
use crate::ports::{self, Word};
use crate::{DockerConfig, engine_error, gvisor, unavailable};

/// How often the ports are dialled while a sandbox reaches them.
pub(crate) const EVERY: Duration = Duration::from_secs(15 * 60);

/// A check that ended less than this ago is not made again.
const SHARED_FOR: Duration = Duration::from_secs(5);

/// How long a check may take.
const LIMIT: Duration = Duration::from_secs(10);

/// The name of this machine in a check's hosts file.
const HOST: &str = "probe";

/// The network that Docker makes itself.
pub(crate) const BRIDGE: &str = "bridge";

/// What Docker takes its networks from when nothing is configured.
const BUILT_IN_POOLS: [&str; 2] = ["172.16.0.0/12", "192.168.0.0/16"];

/// Opens this machine's listeners on one of its addresses, and only there. It is called before each check, so it does
/// nothing when they are open. Its error names the listener that could not be opened, and why.
pub type OpenPorts =
    Arc<dyn Fn(IpAddr) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// What every sandbox of an install of one person has to reach on this machine.
#[derive(Clone)]
pub struct HostPorts {
    /// The TCP ports.
    pub ports: Vec<u16>,
    /// Opens them on the address that sandboxes reach this machine by.
    pub open: OpenPorts,
}

impl fmt::Debug for HostPorts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostPorts")
            .field("ports", &self.ports)
            .finish_non_exhaustive()
    }
}

/// Why sandboxes do not reach this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Closed {
    reason: String,
    cause: Cause,
}

/// How a check ended.
#[derive(Debug, Clone)]
enum Outcome {
    Reached,
    Closed(Closed),
    /// It says nothing of the machine.
    NotCompleted(String, Cause),
    /// No network was free for it.
    NoNetwork(SandboxError),
}

impl From<EngineError> for Outcome {
    fn from(error: EngineError) -> Self {
        let told = engine_error(&error);
        if matches!(error, EngineError::PoolsUsedUp(_)) {
            return Self::NoNetwork(told);
        }
        Self::NotCompleted(format!("the Docker Engine: {error}"), error.cause())
    }
}

#[derive(Debug)]
struct Check {
    ended: Instant,
    outcome: Outcome,
}

/// What is held during a check, so there is one at a time.
#[derive(Debug, Default)]
struct Turn {
    /// This machine's address on Docker's bridge, as the last check that learnt it found it.
    address: Option<IpAddr>,
    /// The last check that had a network.
    last: Option<Check>,
}

/// The checks and what they found.
#[derive(Debug)]
pub(crate) struct Keeper {
    host: HostPorts,
    pools: Vec<String>,
    turn: tokio::sync::Mutex<Turn>,
    /// How many checks have ended.
    checks: AtomicU64,
    /// What the last completed check found. One that was not completed leaves it as it is.
    found: Mutex<Option<Result<(), Closed>>>,
}

impl Keeper {
    pub(crate) fn new(host: HostPorts, pools: Vec<String>) -> Self {
        Self {
            host,
            pools,
            turn: tokio::sync::Mutex::default(),
            checks: AtomicU64::default(),
            found: Mutex::default(),
        }
    }

    fn found(&self) -> Option<Result<(), Closed>> {
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the last completed check reached the machine.
    pub(crate) fn passes(&self) -> bool {
        matches!(self.found(), Some(Ok(())))
    }

    /// Why no sandbox is made now, by the last completed check.
    pub(crate) fn limit(&self) -> Option<String> {
        match self.found() {
            None => Some("no check has shown yet that a sandbox reaches this machine".to_owned()),
            Some(found) => found.err().map(|closed| closed.reason),
        }
    }

    /// How many checks have ended, for [`Self::ended_since`].
    pub(crate) fn checks(&self) -> u64 {
        self.checks.load(Ordering::Acquire)
    }

    /// Whether a check, which holds a network, has ended since there were `checks`. Waits for one that goes on.
    pub(crate) async fn ended_since(&self, checks: u64) -> bool {
        let _turn = self.turn.lock().await;
        self.checks() != checks
    }

    /// Lets a create go on when sandboxes reach this machine; checks when the last check did not say so.
    ///
    /// # Errors
    /// [`SandboxError::HostUnreachable`] with what to do, [`SandboxError::LimitReached`] when no network is free for
    /// the check, [`SandboxError::Unavailable`] when it could not be completed.
    pub(crate) async fn pass<E: Engine>(
        &self,
        engine: &E,
        config: &DockerConfig,
        runtime: Option<&str>,
    ) -> Result<(), SandboxError> {
        if self.passes() {
            return Ok(());
        }
        let came = Instant::now();
        let mut turn = self.turn.lock().await;
        if self.passes() {
            return Ok(());
        }
        if let Some(last) = &turn.last
            && last.ended.elapsed() < SHARED_FOR
        {
            // Those who waited for the same check share its answer, so they do not wait for one another's. That check
            // may have started before this caller arrived.
            if last.ended >= came {
                return answer(&last.outcome);
            }
            if let Some(Err(closed)) = self.found() {
                return answer(&Outcome::Closed(closed));
            }
            tokio::time::sleep_until(last.ended + SHARED_FOR).await;
        }
        answer(&self.check(&mut turn, engine, config, runtime).await)
    }

    /// Checks now, whatever the last check found.
    pub(crate) async fn look<E: Engine>(
        &self,
        engine: &E,
        config: &DockerConfig,
        runtime: Option<&str>,
    ) {
        let mut turn = self.turn.lock().await;
        self.check(&mut turn, engine, config, runtime).await;
    }

    async fn check<E: Engine>(
        &self,
        turn: &mut Turn,
        engine: &E,
        config: &DockerConfig,
        runtime: Option<&str>,
    ) -> Outcome {
        let name = format!("{}{}", crate::PROBE_PREFIX, Uuid::now_v7().simple());
        let learns = format!("{name}-host");
        let probe = async {
            self.probe(&mut turn.address, engine, config, runtime, &name, &learns)
                .await
                .unwrap_or_else(|outcome| outcome)
        };
        let outcome = tokio::time::timeout(LIMIT, probe)
            .await
            .unwrap_or_else(|_| {
                Outcome::NotCompleted(
                    format!(
                        "the probe container did not end within {} s",
                        LIMIT.as_secs()
                    ),
                    Cause::new("no answer in ").duration(LIMIT),
                )
            });
        // A create waits for this, also with an engine that hangs. What is not removed now is removed by a later sweep.
        let _ = tokio::time::timeout(LIMIT, async {
            let _ = engine.remove_container(&learns).await;
            let _ = engine.remove_container(&name).await;
            let _ = engine.remove_network(&name).await;
        })
        .await;
        self.checks.fetch_add(1, Ordering::AcqRel);
        self.keep(&outcome);
        if !matches!(outcome, Outcome::NoNetwork(_)) {
            turn.last = Some(Check {
                ended: Instant::now(),
                outcome: outcome.clone(),
            });
        }
        outcome
    }

    fn keep(&self, outcome: &Outcome) {
        let new = match outcome {
            Outcome::Reached => Ok(()),
            Outcome::Closed(closed) => Err(closed.clone()),
            Outcome::NotCompleted(_, cause) => {
                tracing::warn!(cause = %cause, "the check that sandboxes reach this machine was not completed");
                return;
            }
            Outcome::NoNetwork(_) => {
                tracing::warn!("no network was free to check that sandboxes reach this machine");
                return;
            }
        };
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if found.as_ref() != Some(&new) {
            match &new {
                Ok(()) => tracing::info!("sandboxes reach this machine"),
                Err(closed) => tracing::warn!(
                    cause = %closed.cause,
                    "sandboxes do not reach this machine, so no new one is made"
                ),
            }
            *found = Some(new);
        }
    }

    async fn probe<E: Engine>(
        &self,
        known: &mut Option<IpAddr>,
        engine: &E,
        config: &DockerConfig,
        runtime: Option<&str>,
        name: &str,
        learns: &str,
    ) -> Result<Outcome, Outcome> {
        let image = config.probe_image.as_ref().ok_or_else(|| {
            let missing = "no image is set to check with that sandboxes reach this machine";
            Outcome::NotCompleted(missing.to_owned(), Cause::new(missing))
        })?;
        let resolved = engine
            .image(&image.reference, &image.digest)
            .await?
            .ok_or_else(|| {
                let missing =
                    "the image to check with that sandboxes reach this machine is missing";
                Outcome::NotCompleted(
                    format!("{missing}: {}", image.reference),
                    Cause::new(missing),
                )
            })?;
        let host = || {
            vec![HostName {
                name: HOST.to_owned(),
                address: None,
            }]
        };
        let address = match *known {
            Some(address) if !matches!(self.found(), Some(Err(_))) => address,
            // After a failure the address is asked for again: the bridge may have another one now.
            _ => {
                let argv = ["getent", "hosts", HOST].map(str::to_owned).to_vec();
                let mut container =
                    ports::container(config, runtime, learns, resolved.clone(), argv);
                container.network = Some(BRIDGE.to_owned());
                container.host_names = host();
                let said = gvisor::said(engine, &container, 256).await?;
                let address = said
                    .split_whitespace()
                    .next()
                    .and_then(|word| word.parse().ok())
                    .ok_or_else(|| {
                        let unclear = "a container does not know this machine's address";
                        Outcome::NotCompleted(unclear.to_owned(), Cause::new(unclear))
                    })?;
                *known = Some(address);
                address
            }
        };
        if let Err(reason) = (self.host.open)(address).await {
            let cause = Cause::new("a listener is not open: ").length_of(&reason);
            return Ok(Outcome::Closed(Closed { reason, cause }));
        }
        engine
            .create_network(&NetworkSpec {
                name: name.to_owned(),
                internal: false,
                fixed_addresses: false,
                labels: [(label::INSTALL.to_owned(), config.install.0.to_string())].into(),
            })
            .await?;
        let container = ports::container(config, runtime, name, resolved, Vec::new());
        let to = (HOST.to_owned(), host());
        let said = ports::dial(engine, config, container, to, &self.host.ports).await?;
        let Some(words) = ports::words(&self.host.ports, &said) else {
            let unclear = "the probe container gave an unclear answer";
            return Err(Outcome::NotCompleted(
                unclear.to_owned(),
                Cause::new(unclear),
            ));
        };
        let failed = |word: &Word| !matches!(word, Word::Connected | Word::Error);
        if let Some((port, word)) = words.iter().find(|(_, word)| failed(word)) {
            let advice = advice(
                Firewall::of(Path::new("/")).await,
                address,
                &self.host.ports,
                &self.pools,
            );
            return Ok(Outcome::Closed(Closed {
                reason: format!("port {port} of {address} ({}); {advice}", word.as_str()),
                cause: Cause::new("port ")
                    .number(usize::from(*port))
                    .words(": ")
                    .words(word.as_str()),
            }));
        }
        if let Some((port, _)) = words.iter().find(|(_, word)| *word == Word::Error) {
            return Err(Outcome::NotCompleted(
                format!("the probe container could not dial port {port}"),
                Cause::new("could not dial port ").number(usize::from(*port)),
            ));
        }
        Ok(Outcome::Reached)
    }
}

fn answer(outcome: &Outcome) -> Result<(), SandboxError> {
    match outcome {
        Outcome::Reached => Ok(()),
        Outcome::Closed(closed) => Err(SandboxError::HostUnreachable {
            reason: closed.reason.clone(),
        }),
        Outcome::NotCompleted(reason, _) => Err(unavailable(reason.clone())),
        Outcome::NoNetwork(error) => Err(error.clone()),
    }
}

/// The firewall front ends whose command is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Firewall {
    Ufw,
    Firewalld,
    Unknown,
}

impl Firewall {
    /// The one in use on the system below `root`.
    async fn of(root: &Path) -> Self {
        let ufw = tokio::fs::read_to_string(root.join("etc/ufw/ufw.conf")).await;
        if ufw.is_ok_and(|text| text.lines().any(|line| line.trim() == "ENABLED=yes")) {
            return Self::Ufw;
        }
        match tokio::fs::try_exists(root.join("run/firewalld.pid")).await {
            Ok(true) => Self::Firewalld,
            _ => Self::Unknown,
        }
    }
}

/// The pools that a network with a way to `address` may come from; only what is a range is ever put in a command.
fn ranges(address: IpAddr, pools: &[String]) -> Vec<&str> {
    let is_range = |pool: &&str| {
        pool.split_once('/').is_some_and(|(base, prefix)| {
            prefix.parse::<u8>().is_ok_and(|bits| bits <= 128)
                && base
                    .parse::<IpAddr>()
                    .is_ok_and(|base| base.is_ipv4() == address.is_ipv4())
        })
    };
    let configured: Vec<&str> = pools.iter().map(String::as_str).filter(is_range).collect();
    if configured.is_empty() {
        return BUILT_IN_POOLS.to_vec();
    }
    configured
}

/// What the person has to do so that sandboxes reach the ports.
fn advice(firewall: Firewall, address: IpAddr, ports: &[u16], pools: &[String]) -> String {
    let ranges = ranges(address, pools);
    let list = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    match firewall {
        Firewall::Ufw => {
            let commands: Vec<String> = ranges
                .iter()
                .map(|range| {
                    format!("ufw allow in from {range} to {address} port {list} proto tcp")
                })
                .collect();
            format!(
                "the firewall is ufw, run as root: {}",
                commands.join(" && ")
            )
        }
        Firewall::Firewalld => {
            let family = if address.is_ipv4() { "ipv4" } else { "ipv6" };
            let mut commands: Vec<String> = Vec::new();
            for range in ranges {
                for port in ports {
                    commands.push(format!(
                        "firewall-cmd --permanent --zone=docker --add-rich-rule='rule family=\"{family}\" source \
                         address=\"{range}\" destination address=\"{address}\" port port=\"{port}\" protocol=\"tcp\" \
                         accept'"
                    ));
                }
            }
            commands.push("firewall-cmd --reload".to_owned());
            format!(
                "the firewall is firewalld, run as root: {}",
                commands.join(" && ")
            )
        }
        Firewall::Unknown => format!(
            "no known firewall front end; allow TCP {address}:{list} from {}",
            ranges.join(" and ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1));

    #[test]
    fn the_command_fits_the_firewall() {
        let pool = ["10.9.0.0/16".to_owned()];
        assert_eq!(
            advice(Firewall::Ufw, ADDRESS, &[8080, 15002], &pool),
            "the firewall is ufw, run as root: ufw allow in from 10.9.0.0/16 to 172.17.0.1 port 8080,15002 proto tcp"
        );
        assert_eq!(
            advice(Firewall::Firewalld, ADDRESS, &[8080], &pool),
            "the firewall is firewalld, run as root: firewall-cmd --permanent --zone=docker --add-rich-rule='rule \
             family=\"ipv4\" source address=\"10.9.0.0/16\" destination address=\"172.17.0.1\" port port=\"8080\" \
             protocol=\"tcp\" accept' && firewall-cmd --reload"
        );
        assert_eq!(
            advice(Firewall::Unknown, ADDRESS, &[8080], &[]),
            "no known firewall front end; allow TCP 172.17.0.1:8080 from 172.16.0.0/12 and 192.168.0.0/16"
        );
    }

    #[test]
    fn only_ranges_of_the_same_family_are_named() {
        let pools =
            ["fd00::/64", "10.9.0.0/16", "10.0.0.0/8; reboot", "nothing"].map(str::to_owned);
        assert_eq!(ranges(ADDRESS, &pools), ["10.9.0.0/16"]);
    }

    #[tokio::test]
    async fn the_firewall_in_use_is_found() {
        // A test directory with a fresh UUID in its name.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let root = std::env::temp_dir().join(format!("krishiv-reach-{}", Uuid::now_v7().simple()));
        let made = async {
            assert_eq!(Firewall::of(&root).await, Firewall::Unknown);
            tokio::fs::create_dir_all(root.join("run")).await?;
            tokio::fs::write(root.join("run/firewalld.pid"), "1").await?;
            assert_eq!(Firewall::of(&root).await, Firewall::Firewalld);
            tokio::fs::create_dir_all(root.join("etc/ufw")).await?;
            tokio::fs::write(root.join("etc/ufw/ufw.conf"), "ENABLED=no\n").await?;
            assert_eq!(Firewall::of(&root).await, Firewall::Firewalld);
            tokio::fs::write(root.join("etc/ufw/ufw.conf"), "# x\nENABLED=yes\n").await?;
            assert_eq!(Firewall::of(&root).await, Firewall::Ufw);
            tokio::fs::remove_dir_all(&root).await
        };
        assert!(made.await.is_ok());
    }
}
