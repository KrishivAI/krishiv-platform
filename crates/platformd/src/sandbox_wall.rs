// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which ports of this machine no sandbox may reach: the list that the Docker backend checks from inside a container
//! (`DockerConfig::wall_ports`).
//!
//! The list is taken from what `platformd` is really configured with, so that a changed port cannot be left out. What
//! `platformd` cannot know of, whoever installs the platform names in [`EXTRA_PORTS`].

use krishiv_platform_sandbox_backend::InstallKind;

use crate::compute_loop::{Computes, LOCAL_HOST, LOCAL_PORTS};
use crate::serve::{ServeConfig, ServeError};

/// More TCP ports of this machine that no sandbox may reach, separated by commas: those of programs that are not the
/// platform's, such as another console or an administrator's database, and the port a container of the platform is
/// given on this machine when it is another than the one it listens on.
pub const EXTRA_PORTS: &str = "KRISHIV_SANDBOXES_WALL_EXTRA_PORTS";

/// The most ports that are checked. The check dials them all at once from one container.
const MOST_PORTS: usize = 512;

/// The ports of [`EXTRA_PORTS`] through `var`; none when it is unset or empty.
///
/// # Errors
/// [`ServeError::Config`] naming the variable and the part of it that is not a port.
pub fn extra_ports(var: &impl Fn(&str) -> Option<String>) -> Result<Vec<u16>, ServeError> {
    let Some(list) = var(EXTRA_PORTS).filter(|list| !list.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    list.split(',')
        .map(|part| crate::sandbox_loop::port(EXTRA_PORTS, part.trim()))
        .collect()
}

/// The ports to check in an install of this kind, in order and each once: those of the listeners of `config`, those of
/// its databases, those its compute members may take, and `extra`.
///
/// An install one person uses is one trust domain. Its sandboxes may reach this machine, so there is nothing to check
/// and the list is empty, whatever `extra` says.
///
/// A port that nothing listens on is checked as well as any other: the check asks whether the firewall drops the
/// connection, and a port that refuses one is open to sandboxes. So a database's port is in the list wherever the
/// database is, and the members' ports are whether or not members run.
///
/// # Errors
/// [`ServeError::Config`] when a listener is given port 0, because the system picks its port and nobody could check
/// it, and when there are more than 512 ports.
pub fn wall_ports(
    install: InstallKind,
    config: &ServeConfig,
    extra: &[u16],
) -> Result<Vec<u16>, ServeError> {
    if install == InstallKind::SinglePerson {
        return Ok(Vec::new());
    }
    // Every field by name: whoever gives the configuration another listener has to decide here whether it belongs in
    // the list.
    let ServeConfig {
        app,
        cross_org,
        position,
        housekeeping,
        public,
        ops,
        compute_internal,
        // A socket in the file system, which a container is not given.
        programs_socket: _,
        mcp_spool_dir: _,
        programs_tls,
        // Its routes are served on the program listeners above; it opens none of its own.
        router: _,
        // Who may come over the socket; no listener.
        external_uid: _,
        computes,
        object_store: _,
        console_dir: _,
        forwarded: _,
        console_url: _,
        authority_dir: _,
        root_key: _,
        storage_root: _,
        samples_dir: _,
        limits: _,
        egress: _,
        oidc_secrets: _,
        admission: _,
        // It opens no listener: its agents are processes of this machine.
        sandboxes: _,
        // It opens no listener: it only says where backups are written.
        backup: _,
        jobs: _,
        mail: _,
        compute: _,
    } = config;
    let listeners = [
        ("public", Some(public)),
        ("ops", Some(ops)),
        ("compute-internal", compute_internal.as_ref()),
        ("programs TLS", programs_tls.as_ref().map(|tls| &tls.addr)),
    ];
    let mut ports = extra.to_vec();
    for (name, address) in listeners {
        match address.map(std::net::SocketAddr::port) {
            Some(0) => {
                return Err(ServeError::Config(format!(
                    "the {name} listener has port 0, so whether sandboxes are kept off it cannot be checked: give it \
                     a port"
                )));
            }
            port => ports.extend(port),
        }
    }
    ports.extend([app, cross_org, position, housekeeping].map(|database| database.get_port()));
    match computes {
        // On the loopback address no container reaches them.
        Some(Computes::Local(computes)) if !computes.local.host.is_loopback() => {
            ports.extend(computes.local.ports.clone());
        }
        // The members of the other backend run in a cluster, not on this machine.
        Some(Computes::Local(_) | Computes::Kubernetes(_)) | None => {}
    }
    ports.sort_unstable();
    ports.dedup();
    if ports.len() > MOST_PORTS {
        return Err(ServeError::Config(format!(
            "{} ports of this machine would have to be checked to keep sandboxes off them, and {MOST_PORTS} is the \
             most: let compute members listen on the loopback address ({LOCAL_HOST}), or give them fewer ports \
             ({LOCAL_PORTS})",
            ports.len()
        )));
    }
    Ok(ports)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a test stops where it fails")]

    use krishiv_platform_api::limits::RequestLimits;
    use krishiv_platform_identity::authority::ListenerNames;
    use krishiv_platform_identity::secret_ref::EnvOrFile;
    use krishiv_platform_outbound::Egress;
    use sqlx::postgres::PgConnectOptions;

    use super::*;
    use crate::programs_tls::ProgramsTlsConfig;
    use crate::settings_file::{JobSettings, MailSettings};

    fn config(public: &str, ops: &str, compute_internal: Option<&str>) -> ServeConfig {
        let database = || {
            PgConnectOptions::new_without_pgpass()
                .host("db.example")
                .port(6432)
        };
        ServeConfig {
            app: database(),
            cross_org: database(),
            position: database(),
            housekeeping: database().port(6433),
            public: public.parse().unwrap(),
            ops: ops.parse().unwrap(),
            object_store: None,
            console_dir: None,
            forwarded: None,
            console_url: "https://console.example".to_owned(),
            programs_socket: None,
            mcp_spool_dir: None,
            programs_tls: None,
            router: None,
            external_uid: None,
            compute_internal: compute_internal.map(|address| address.parse().unwrap()),
            authority_dir: None,
            root_key: None,
            sandboxes: None,
            computes: None,
            jobs: JobSettings::default(),
            mail: MailSettings::default(),
            compute: Default::default(),
            storage_root: None,
            samples_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
            admission: krishiv_platform_computes::admission::Admission::default(),
            backup: crate::backup::targets::BackupSettings::default(),
            limits: RequestLimits::default(),
        }
    }

    #[test]
    fn an_install_of_several_people_checks_every_listener_the_databases_and_the_extra_ports_once() {
        let config = config("0.0.0.0:8443", "127.0.0.1:9100", Some("127.0.0.1:9200"));
        assert_eq!(
            wall_ports(InstallKind::MultiPerson, &config, &[8080, 9100, 80]).unwrap(),
            [80, 6432, 6433, 8080, 8443, 9100, 9200]
        );
    }

    #[test]
    fn a_listener_that_is_not_configured_is_not_in_the_list() {
        let config = config("[::]:443", "127.0.0.1:9100", None);
        assert_eq!(
            wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap(),
            [443, 6432, 6433, 9100]
        );
    }

    fn programs_tls(address: &str) -> Option<ProgramsTlsConfig> {
        Some(ProgramsTlsConfig {
            addr: address.parse().unwrap(),
            names: ListenerNames::default(),
            root_file: None,
        })
    }

    #[test]
    fn the_programs_tls_listener_is_checked_and_needs_a_port() {
        let mut config = config("0.0.0.0:443", "127.0.0.1:9100", None);
        config.programs_tls = programs_tls("0.0.0.0:9300");
        assert_eq!(
            wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap(),
            [443, 6432, 6433, 9100, 9300]
        );
        config.programs_tls = programs_tls("0.0.0.0:0");
        let refused = wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap_err();
        assert!(
            refused.to_string().contains("the programs TLS listener"),
            "{refused}"
        );
    }

    /// The settings of compute members on `host` that take `ports`.
    fn members(host: &str, ports: &str) -> Option<Computes> {
        use crate::compute_loop as names;
        Computes::from_vars(&|name| {
            let value = match name {
                names::LOCAL_ENGINE => "/opt/krishiv",
                names::LOCAL_ENGINE_VERSION => "0.2.0",
                names::LOCAL_ENGINE_MEMBER_ID => "true",
                names::LOCAL_ROOT => "/var/lib/computes",
                LOCAL_HOST => host,
                LOCAL_PORTS => ports,
                _ => return None,
            };
            Some(value.to_owned())
        })
        .unwrap()
    }

    #[test]
    fn the_members_ports_are_checked_unless_members_listen_on_the_loopback_address() {
        let mut config = config("0.0.0.0:443", "127.0.0.1:9100", None);
        for (host, want) in [
            ("127.0.0.1", vec![443, 6432, 6433, 9100]),
            ("::1", vec![443, 6432, 6433, 9100]),
            (
                "0.0.0.0",
                vec![443, 6432, 6433, 9100, 20000, 20001, 20002, 20003],
            ),
            (
                "192.168.1.5",
                vec![443, 6432, 6433, 9100, 20000, 20001, 20002, 20003],
            ),
        ] {
            config.computes = members(host, "20000-20003");
            assert!(config.computes.is_some());
            assert_eq!(
                wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap(),
                want,
                "{host}"
            );
        }
    }

    #[test]
    fn more_ports_than_one_check_dials_are_refused() {
        let mut config = config("0.0.0.0:443", "127.0.0.1:9100", None);
        // With the four other ports, exactly the most.
        config.computes = members("0.0.0.0", "20000-20507");
        let most = wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap();
        assert_eq!(most.len(), MOST_PORTS);
        let refused = wall_ports(InstallKind::MultiPerson, &config, &[8080]).unwrap_err();
        assert!(refused.to_string().contains(LOCAL_PORTS), "{refused}");
    }

    #[test]
    fn an_install_of_one_person_checks_nothing() {
        let config = config("0.0.0.0:0", "127.0.0.1:9100", None);
        assert_eq!(
            wall_ports(InstallKind::SinglePerson, &config, &[8080]).unwrap(),
            [0_u16; 0]
        );
    }

    #[test]
    fn a_listener_whose_port_the_system_picks_is_refused_by_name() {
        for (config, name) in [
            (config("0.0.0.0:0", "127.0.0.1:9100", None), "public"),
            (config("0.0.0.0:443", "127.0.0.1:0", None), "ops"),
            (
                config("0.0.0.0:443", "127.0.0.1:9100", Some("127.0.0.1:0")),
                "compute-internal",
            ),
        ] {
            let refused = wall_ports(InstallKind::MultiPerson, &config, &[]).unwrap_err();
            assert!(
                refused
                    .to_string()
                    .contains(&format!("the {name} listener")),
                "{refused}"
            );
        }
    }

    #[test]
    fn the_extra_ports_are_a_list_and_what_is_no_port_is_refused() {
        let read = |text: &str| extra_ports(&|name| (name == EXTRA_PORTS).then(|| text.to_owned()));
        assert_eq!(extra_ports(&|_| None).unwrap(), [0_u16; 0]);
        assert_eq!(read(" ").unwrap(), [0_u16; 0]);
        assert_eq!(read("8080, 5433").unwrap(), [8080, 5433]);
        for wrong in ["0", "65536", "8080,", "8080 5433", "8000-8100", "http"] {
            let refused = read(wrong).unwrap_err().to_string();
            assert!(refused.contains(EXTRA_PORTS), "{wrong}: {refused}");
        }
    }
}
