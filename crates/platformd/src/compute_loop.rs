// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `serve`'s compute manager loop for the `local` backend (J6-A2): with [`LOCAL_ENGINE`] set, `serve` runs one
//! [`Executor`] beside its listeners, so a compute asked to start gets a member: a `krishiv server` child of
//! `platformd` ([`LocalBackend`]), checked ready by the admin probe ([`AdminProbe`]) and given the spec of
//! [`PlatformSpecs`]. Without it `serve` runs no loop (logged once): a compute asked to start stays `starting`.
//!
//! The loop needs the install authority ([`crate::serve::AUTHORITY_DIR`]; a configured engine without it is a
//! configuration error) and an install: it waits for the program certificate, so a `serve` started before `init`
//! begins after it, polling every [`WAIT_INSTALL`]. Then, once per process: the `platform` signer is read or
//! made in the authority directory and its public key published `current` in `signing_keys` (which retires any
//! other `current` key); the backend is opened off the runtime (its start sweep blocks); the executor serves
//! until the shutdown's first stage, as the housekeeping loop does. A failure of any of these is logged and the
//! whole start tried again.
//!
//! With an engine that takes the catalog settings ([`LOCAL_ENGINE_CATALOGS`]), the compute-internal listener and
//! the managed storage root ([`crate::managed::STORAGE_ROOT`]), a member declares its workspace's live catalogs ([`PlatformSpecs::with_catalogs`], `catalog_wiring`): the
//! Iceberg root it reaches the listener at and its workspace's folder. Without any of the three it declares none
//! (logged once), and a statement on it sees no workspace catalog.
//!
//! *Readings mine:* `compute.local_users` is not configured here yet (members run as `platformd`'s user, the
//! compose form); the install's size list is the open edition's default, as the compute routes'.

use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::backend::InstallId;
use krishiv_platform_computes::local::{AdminProbe, LocalBackend, LocalConfig};
use krishiv_platform_computes::pass::Executor;
use krishiv_platform_computes::reconcile::Policy;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::start_queue;
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_identity::authority::ProgramCertificate;
use krishiv_platform_identity::signer::{PLATFORM_ISSUER, Signer};
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use uuid::Uuid;

use crate::compute_internal::ICEBERG_ROOT;
use crate::compute_specs::{CatalogWiring, LocalEngine, MemberCredentials, PlatformSpecs};
use crate::install_authority::InstallAuthority;
use crate::log_text::{error_text, log_error};
use crate::serve::{ServeError, log};

/// The engine binary `local` members run; set, `serve` runs the compute loop.
pub const LOCAL_ENGINE: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE";
/// That binary's exact version (required with it).
pub const LOCAL_ENGINE_VERSION: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION";
/// `true` when the binary takes `krishiv.server.memberId` (engine need CM-E1), `false` for an older one (its members
/// are started below the identity floor). Required with the engine, no default: a wrong guess either way fails every
/// start (an older engine refuses the key; a CM-E1 engine without it answers an empty member id).
pub const LOCAL_ENGINE_MEMBER_ID: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_MEMBER_ID";
/// `true` when the binary takes the catalog settings (a `token` file read per request and `option.actAsUser`,
/// engine PR #1239), so members declare their workspace's catalogs; `false` or unset for an older one, which
/// refuses those keys at start: its members declare no catalog. Unlike [`LOCAL_ENGINE_MEMBER_ID`] it has a
/// default, since `false` on a newer engine only leaves the catalogs out.
pub const LOCAL_ENGINE_CATALOGS: &str = "KRISHIV_COMPUTES_LOCAL_ENGINE_CATALOGS";
/// The members' directories (`<data dir>/computes`; required with the engine).
pub const LOCAL_ROOT: &str = "KRISHIV_COMPUTES_LOCAL_ROOT";
/// The ports members take, `first-last`, two each (required with the engine).
pub const LOCAL_PORTS: &str = "KRISHIV_COMPUTES_LOCAL_PORTS";
/// The address members bind; default `127.0.0.1`.
pub const LOCAL_HOST: &str = "KRISHIV_COMPUTES_LOCAL_HOST";
/// The host name clients reach members at; default `localhost`. `none`: clients cannot reach them, and no address is
/// given (the compose form).
pub const LOCAL_ADVERTISED_HOST: &str = "KRISHIV_COMPUTES_LOCAL_ADVERTISED_HOST";
/// The cgroup v2 directory delegated to `platformd`; unset: the form without one (limits not enforced).
pub const LOCAL_CGROUP: &str = "KRISHIV_COMPUTES_LOCAL_CGROUP";
/// The `krishiv-logwriter` binary; unset: members' output goes to files in their directory.
pub const LOCAL_LOG_WRITER: &str = "KRISHIV_COMPUTES_LOCAL_LOG_WRITER";

/// How often the loop looks for the install before `init`.
pub const WAIT_INSTALL: Duration = Duration::from_secs(5);

/// The `local` compute settings ([`LOCAL_ENGINE`] and the rest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalComputes {
    /// The engine members run.
    pub engine: LocalEngine,
    /// Where and how they run.
    pub local: LocalConfig,
}

impl LocalComputes {
    /// The settings through `var`; `None` when [`LOCAL_ENGINE`] is unset or empty.
    ///
    /// # Errors
    /// [`ServeError::Config`] naming the variable that is missing or malformed.
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ServeError> {
        let set = |name: &str| var(name).filter(|v| !v.is_empty());
        let Some(binary) = set(LOCAL_ENGINE) else {
            return Ok(None);
        };
        let required = |name: &str| {
            set(name).ok_or_else(|| {
                ServeError::Config(format!("{name} is not set (required with {LOCAL_ENGINE})"))
            })
        };
        let member_id = match required(LOCAL_ENGINE_MEMBER_ID)?.as_str() {
            "false" => false,
            "true" => true,
            other => {
                return Err(ServeError::Config(format!(
                    "{LOCAL_ENGINE_MEMBER_ID}: `{other}` is not true or false"
                )));
            }
        };
        let catalogs = match set(LOCAL_ENGINE_CATALOGS).as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(ServeError::Config(format!(
                    "{LOCAL_ENGINE_CATALOGS}: `{other}` is not true or false"
                )));
            }
        };
        let ports_text = required(LOCAL_PORTS)?;
        let bad_ports = || {
            ServeError::Config(format!(
                "{LOCAL_PORTS}: `{ports_text}` is not first-last with first <= last"
            ))
        };
        let (first, last) = ports_text.split_once('-').ok_or_else(bad_ports)?;
        let (first, last) = (
            first.trim().parse::<u16>().map_err(|_| bad_ports())?,
            last.trim().parse::<u16>().map_err(|_| bad_ports())?,
        );
        if first > last {
            return Err(bad_ports());
        }
        if first == last {
            return Err(ServeError::Config(format!(
                "{LOCAL_PORTS}: `{ports_text}` is one port; a member takes two"
            )));
        }
        let host = match set(LOCAL_HOST) {
            None => IpAddr::from([127, 0, 0, 1]),
            Some(text) => text.parse().map_err(|_| {
                ServeError::Config(format!("{LOCAL_HOST}: `{text}` is not an IP address"))
            })?,
        };
        Ok(Some(Self {
            engine: LocalEngine {
                binary: PathBuf::from(binary),
                version: required(LOCAL_ENGINE_VERSION)?,
                member_id,
                catalogs,
            },
            local: LocalConfig {
                root: PathBuf::from(required(LOCAL_ROOT)?),
                ports: first..=last,
                host,
                advertised_host: match set(LOCAL_ADVERTISED_HOST) {
                    None => Some("localhost".into()),
                    Some(host) => (host != "none").then_some(host),
                },
                cgroup: set(LOCAL_CGROUP).map(PathBuf::from),
                local_users: None,
                log_writer: set(LOCAL_LOG_WRITER).map(PathBuf::from),
            },
        }))
    }
}

/// The signer's keys and tokens for the members (see [`MemberCredentials`]).
struct SignerCredentials(Arc<Signer>);

impl MemberCredentials for SignerCredentials {
    fn verification_keys(
        &self,
    ) -> Result<String, krishiv_platform_computes::backend::BackendError> {
        self.0.jwks().map_err(
            |e| krishiv_platform_computes::backend::BackendError::Unavailable {
                reason: e.to_string(),
            },
        )
    }

    fn member_token(
        &self,
        key: &krishiv_platform_computes::claims::ComputeKey,
        member: krishiv_platform_computes::backend::MemberId,
    ) -> Result<
        krishiv_platform_computes::backend::MemberToken,
        krishiv_platform_computes::backend::BackendError,
    > {
        self.0
            .compute_internal_token(key.org_id, key.workspace_id, member.0, SystemTime::now())
            .map(krishiv_platform_computes::backend::MemberToken::new)
            .map_err(
                |e| krishiv_platform_computes::backend::BackendError::Unavailable {
                    reason: e.to_string(),
                },
            )
    }
}

/// Publishes `signer`'s public key as the `platform` issuer's `current` key (a repeat is accepted) and retires every
/// other `current` key of the issuer in the same statement: with one key and no rotation, such a key is one this
/// install no longer signs with (its signer file was removed). Returns the retired kids.
pub(crate) async fn publish(store: &Store, signer: &Signer) -> Result<Vec<String>, StoreError> {
    let not_before = signer
        .not_before()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mut tx = store.cross_organization().await?;
    let retired: Vec<String> = sqlx::query_scalar(
        "SELECT signing_key_publish_current($1, $2, $3, to_timestamp($4::double precision))",
    )
    .bind(PLATFORM_ISSUER)
    .bind(signer.kid())
    .bind(signer.public_key())
    .bind(not_before)
    .fetch_all(&mut *tx)
    .await
    .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(retired)
}

/// Gives the install's admission row the settings file's bounds.
async fn start_limits(store: &Store, admission: &Admission) -> Result<(), StoreError> {
    let mut tx = store.cross_organization().await?;
    start_queue::set_limits(&mut tx, admission.slots()).await?;
    tx.commit().await?;
    Ok(())
}

/// Runs the compute loop until `stop` (see the module doc). Every failure before the executor serves (no install
/// yet, the signer, its publish, the install id, the backend's start) is logged and tried again after
/// [`WAIT_INSTALL`]; it never ends the process, and a fixed cause (a cgroup delegated, a volume mounted) is picked up
/// at the next try. `compute_internal` is the base URL members reach the compute-internal listener at
/// ([`LocalBackend::with_compute_internal`]); `None` when `serve` has no such listener. `keys` is that listener's
/// verifier's key set: asked to reload once the signer's key is published, so a member's first token is known.
/// `storage_folder` is the managed storage root's folder; `None` when `serve` has none. `admission` has the bounds of the
/// limit on starts at once, written before the first pass, and when a start is slow. `metrics` counts how long starts waited.
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, which hands over what `serve` started"
)]
pub(crate) async fn run(
    store: Store,
    authority: Arc<InstallAuthority>,
    computes: LocalComputes,
    compute_internal: Option<String>,
    keys: Option<PlatformKeys>,
    storage_folder: Option<PathBuf>,
    admission: Admission,
    metrics: Arc<Metrics>,
    stop: impl Future<Output = ()> + Send,
) {
    tokio::pin!(stop);
    let (certificate, signer, backend) = loop {
        let started = match start(
            &store,
            &authority,
            &computes.local,
            compute_internal.as_deref(),
        )
        .await
        {
            Ok(Some(ready)) => start_limits(&store, &admission)
                .await
                .map(|()| Some(ready))
                .map_err(|e| format!("the limits on starts: {e}")),
            other => other,
        };
        match started {
            Ok(Some(ready)) => {
                if let Some(keys) = &keys {
                    keys.reload_soon();
                }
                break ready;
            }
            Ok(None) => {}
            Err(e) => log("compute_loop_failed", &e),
        }
        tokio::select! {
            () = &mut stop => return,
            () = tokio::time::sleep(WAIT_INSTALL) => {}
        }
    };
    let engine_catalogs = computes.engine.catalogs;
    let specs = PlatformSpecs::new(
        computes.engine,
        SizeList::open_default(),
        certificate,
        Arc::new(SignerCredentials(signer)),
    );
    let specs = match catalog_wiring(engine_catalogs, compute_internal.as_deref(), storage_folder) {
        Some(wiring) => {
            log(
                "compute_loop",
                &format!("members declare catalogs at {}", wiring.iceberg_root),
            );
            specs.with_catalogs(store.clone(), wiring)
        }
        None => {
            log(
                "compute_loop",
                &format!(
                    "members declare no catalogs: needs {LOCAL_ENGINE_CATALOGS}=true, the compute-internal \
                     listener and the managed storage root"
                ),
            );
            specs
        }
    };
    let executor = Executor {
        store: &store,
        holder: Uuid::new_v4(),
        backend: &backend,
        specs: &specs,
        clock: Timestamp::now,
        policy: Policy {
            start_target: admission.start_target(),
            ..Policy::default()
        },
        local_users: None,
        on_failure: |f| {
            log(
                "compute_member_failed",
                &format!(
                    "compute {} ({}) of workspace {}, member {}: {}: {}",
                    f.compute_name,
                    f.key.compute_id,
                    f.key.workspace_id,
                    f.member_id,
                    f.reason,
                    f.message
                ),
            );
        },
        metrics: &metrics,
    };
    log("compute_loop", "serving");
    executor
        .serve(stop, |pass| {
            if let Err(e) = pass {
                log_error("compute_pass_failed", None, e);
            }
        })
        .await;
}

/// The catalogs a member declares: the compute-internal listener's Iceberg root under `compute_internal` (its base
/// URL, no final `/`) and the managed root's `storage_folder`; `None` without either, or when the engine does not
/// take the catalog settings (`engine_catalogs`, [`LOCAL_ENGINE_CATALOGS`]).
pub(crate) fn catalog_wiring(
    engine_catalogs: bool,
    compute_internal: Option<&str>,
    storage_folder: Option<PathBuf>,
) -> Option<CatalogWiring> {
    if !engine_catalogs {
        return None;
    }
    Some(CatalogWiring {
        iceberg_root: format!("{}{ICEBERG_ROOT}/", compute_internal?.trim_end_matches('/')),
        storage_folder: storage_folder?,
    })
}

/// What the executor needs: the program certificate, the published signer and the opened backend.
type Started = (
    Arc<ProgramCertificate>,
    Arc<Signer>,
    LocalBackend<AdminProbe>,
);

/// One try of everything before the executor serves; `None` before `init`, an error (the reason, logged) to try
/// again.
async fn start(
    store: &Store,
    authority: &InstallAuthority,
    local: &LocalConfig,
    compute_internal: Option<&str>,
) -> Result<Option<Started>, String> {
    let Some((certificate, signer)) = prepare(store, authority)
        .await
        .map_err(|e| error_text(&e))?
    else {
        return Ok(None);
    };
    let install = Uuid::parse_str(certificate.authority().install())
        .map(InstallId)
        .map_err(|_| "the install authority's install is not an id".to_owned())?;
    let tls_certificate = Arc::clone(&certificate);
    let probe = AdminProbe::new(Arc::new(move || {
        let pair = tls_certificate.current(SystemTime::now()).ok()?;
        Some(TlsMaterial {
            ca_pem: tls_certificate.authority().root_pem().to_owned(),
            cert_pem: pair.chain_pem,
            key_pem: pair.key_pem,
            domain: String::new(),
        })
    }));
    let config = local.clone();
    let backend = tokio::task::spawn_blocking(move || LocalBackend::new(config, install, probe))
        .await
        .map_err(|e| format!("the local backend: {e}"))?
        .map_err(|e| format!("the local backend: {e}"))?;
    let backend = match compute_internal {
        Some(url) => backend.with_compute_internal(url),
        None => backend,
    };
    Ok(Some((certificate, signer, backend)))
}

/// The program certificate and the published signer, or `None` before `init`.
async fn prepare(
    store: &Store,
    authority: &InstallAuthority,
) -> Result<Option<(Arc<ProgramCertificate>, Arc<Signer>)>, ServeError> {
    let Some(certificate) = authority.program_certificate().await? else {
        return Ok(None);
    };
    let dir = authority.dir().to_path_buf();
    let (signer, made) =
        tokio::task::spawn_blocking(move || Signer::load_or_create(&dir, SystemTime::now()))
            .await
            .map_err(|e| ServeError::Serve(std::io::Error::other(e)))??;
    if made {
        log("platform_signer", &format!("made key {}", signer.kid()));
    }
    for kid in publish(store, &signer).await.map_err(ServeError::Store)? {
        log(
            "platform_signer",
            &format!(
                "retired key {kid}: this install signs with {} only",
                signer.kid()
            ),
        );
    }
    Ok(Some((certificate, Arc::new(signer))))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn members_declare_catalogs_only_with_an_engine_that_takes_them_a_listener_and_a_root() {
        let folder = PathBuf::from("/var/lib/krishiv/lake");
        let wiring = catalog_wiring(true, Some("http://127.0.0.1:7443"), Some(folder.clone()));
        assert_eq!(
            wiring.as_ref().map(|w| w.iceberg_root.as_str()),
            Some("http://127.0.0.1:7443/internal/compute/v1/iceberg/")
        );
        assert_eq!(wiring.map(|w| w.storage_folder), Some(folder.clone()));
        assert_eq!(
            catalog_wiring(true, Some("http://[::1]:7443/"), Some(folder.clone()))
                .map(|w| w.iceberg_root),
            Some("http://[::1]:7443/internal/compute/v1/iceberg/".to_owned()),
            "a final `/` on the base is not doubled"
        );
        assert!(
            catalog_wiring(false, Some("http://127.0.0.1:7443"), Some(folder.clone())).is_none(),
            "an engine without the catalog settings refuses them at start: none declared"
        );
        assert!(
            catalog_wiring(true, None, Some(folder)).is_none(),
            "no listener"
        );
        assert!(
            catalog_wiring(true, Some("http://127.0.0.1:7443"), None).is_none(),
            "no storage root"
        );
    }

    #[test]
    fn no_engine_is_no_loop_and_an_engine_needs_its_version_root_ports_and_member_id_flag()
    -> Result<(), String> {
        assert_eq!(LocalComputes::from_vars(&vars(&[])).ok(), Some(None));
        assert_eq!(
            LocalComputes::from_vars(&vars(&[(LOCAL_ENGINE, "")])).ok(),
            Some(None)
        );
        let base = [
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ROOT, "/var/lib/platformd/computes"),
            (LOCAL_PORTS, "20000-20099"),
            (LOCAL_ENGINE_MEMBER_ID, "false"),
        ];
        for missing in [
            LOCAL_ENGINE_VERSION,
            LOCAL_ROOT,
            LOCAL_PORTS,
            LOCAL_ENGINE_MEMBER_ID,
        ] {
            let some: Vec<_> = base
                .iter()
                .copied()
                .filter(|(k, _)| *k != missing)
                .collect();
            let e = LocalComputes::from_vars(&vars(&some))
                .err()
                .map(|e| e.to_string());
            assert!(e.as_deref().is_some_and(|e| e.contains(missing)), "{e:?}");
        }
        let made = LocalComputes::from_vars(&vars(&base))
            .map_err(|e| e.to_string())?
            .ok_or("the base settings are complete")?;
        assert_eq!(made.local.ports, 20000..=20099);
        assert_eq!(made.local.host, IpAddr::from([127, 0, 0, 1]));
        assert_eq!(made.local.advertised_host.as_deref(), Some("localhost"));
        assert!(!made.engine.member_id);
        assert_eq!(made.local.cgroup, None);
        Ok(())
    }

    #[test]
    fn malformed_ports_hosts_and_member_id_flags_are_refused() {
        let base = [
            (LOCAL_ENGINE, "/bin/krishiv"),
            (LOCAL_ENGINE_VERSION, "0.3.1"),
            (LOCAL_ROOT, "/r"),
        ];
        for (name, value) in [
            (LOCAL_PORTS, "20099-20000"),
            (LOCAL_PORTS, "20000"),
            (LOCAL_PORTS, "20000-20000"),
            (LOCAL_PORTS, "a-b"),
            (LOCAL_HOST, "not an address"),
            (LOCAL_ENGINE_MEMBER_ID, "yes"),
        ] {
            let mut all: Vec<_> = base.to_vec();
            if name != LOCAL_PORTS {
                all.push((LOCAL_PORTS, "20000-20001"));
            }
            if name != LOCAL_ENGINE_MEMBER_ID {
                all.push((LOCAL_ENGINE_MEMBER_ID, "false"));
            }
            all.push((name, value));
            let e = LocalComputes::from_vars(&vars(&all))
                .err()
                .map(|e| e.to_string());
            assert!(
                e.as_deref().is_some_and(|e| e.contains(name)),
                "{name}={value}: {e:?}"
            );
        }
        let mut on = base.to_vec();
        on.extend([
            (LOCAL_PORTS, "20000-20001"),
            (LOCAL_ENGINE_MEMBER_ID, "true"),
        ]);
        assert!(
            matches!(
                LocalComputes::from_vars(&vars(&on)),
                Ok(Some(LocalComputes {
                    engine: LocalEngine {
                        member_id: true,
                        catalogs: false,
                        ..
                    },
                    ..
                }))
            ),
            "the catalog settings are off unless the engine is said to take them"
        );
        on.push((LOCAL_ENGINE_CATALOGS, "true"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Ok(Some(LocalComputes {
                engine: LocalEngine { catalogs: true, .. },
                ..
            }))
        ));
        on.pop();
        on.push((LOCAL_ENGINE_CATALOGS, "yes"));
        assert!(matches!(
            LocalComputes::from_vars(&vars(&on)),
            Err(ServeError::Config(e)) if e.contains(LOCAL_ENGINE_CATALOGS)
        ));
    }
}
