// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Unit tests of `serve.rs` and the modules of `serve/`.

use std::path::PathBuf;

use krishiv_platform_api::console::Console;
use krishiv_platform_api::forwarded::Forwarded;
use krishiv_platform_outbound::Egress;

use super::super::listeners::{browser_origin, forwarded, published_on_loopback};
use super::super::sign_in::rp_id;
use super::super::*;
use crate::managed::STORAGE_ROOT;

/// The document's reserved workspace names are the names the server refuses: the ones reserved for every
/// resource, and the catalog's.
#[test]
fn the_documented_reserved_workspace_names_are_the_refused_ones() {
    use std::collections::BTreeSet;
    let documented: BTreeSet<&str> = krishiv_platform_identity::tenancy::RESERVED_WORKSPACE_NAMES
        .iter()
        .copied()
        .collect();
    let refused: BTreeSet<&str> = krishiv_platform_types::names::RESERVED_NAMES
        .into_iter()
        .chain(krishiv_platform_catalog::names::RESERVED_CATALOG_NAMES)
        .collect();
    assert_eq!(documented, refused);
}

#[test]
fn rp_id_is_the_lower_case_host_without_port_or_path() {
    for (url, id) in [
        ("https://krishiv.example.com", "krishiv.example.com"),
        (
            "https://Krishiv.Example.COM:8470/console/",
            "krishiv.example.com",
        ),
        ("http://localhost:8470", "localhost"),
        ("http://[::1]:8470", "[::1]"),
        ("http://[::1]", "[::1]"),
    ] {
        assert_eq!(rp_id(url), id, "{url}");
    }
}

#[test]
fn a_store_host_the_policy_cannot_name_does_not_stop_the_start() {
    for (endpoint, origin) in [
        ("http://minio:9000", Some("http://minio:9000")),
        ("http://krishiv_minio:9000", None),
        ("http://minio;script-src", None),
    ] {
        let found = browser_origin(endpoint);
        assert_eq!(found, origin, "{endpoint}");
        assert!(
            Console::missing().connect_to(found.as_slice()).is_ok(),
            "{endpoint}"
        );
    }
}

fn rule(vars: &[(&str, &str)]) -> Result<Option<Forwarded>, ServeError> {
    forwarded(&|name: &str| {
        vars.iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| (*v).to_owned())
    })
}

#[test]
fn the_forwarded_rule_is_off_by_default() {
    assert!(matches!(rule(&[]), Ok(None)));
    assert!(matches!(rule(&[(PUBLIC_TRUSTED_PROXIES, "0")]), Ok(None)));
}

#[test]
fn the_forwarded_rule_from_its_variables() {
    let one = rule(&[
        (PUBLIC_TRUSTED_PROXIES, "1"),
        (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
    ]);
    assert!(
        matches!(&one, Ok(Some(r)) if r.trusted().get() == 1 && r.header() == "x-forwarded-for"
            && r.networks().iter().map(ToString::to_string).collect::<Vec<_>>() == ["10.0.0.0/8"]),
        "{one:?}"
    );
    let named = rule(&[
        (PUBLIC_TRUSTED_PROXIES, " 2 "),
        (PUBLIC_FORWARDED_HEADER, "X-Real-Forwarded"),
        (
            PUBLIC_TRUSTED_NETWORKS,
            " 10.0.0.0/8, ,2001:db8::/32 , 192.0.2.7",
        ),
    ]);
    assert!(
        matches!(&named, Ok(Some(r)) if r.trusted().get() == 2 && r.header() == "x-real-forwarded"
            && r.networks().len() == 3),
        "{named:?}"
    );
}

#[test]
fn a_malformed_or_lonely_forwarded_variable_is_refused() {
    for vars in [
        &[(PUBLIC_TRUSTED_PROXIES, "-1")][..],
        &[(PUBLIC_TRUSTED_PROXIES, "one")][..],
        &[(PUBLIC_FORWARDED_HEADER, "x-forwarded-for")][..],
        &[(PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8")][..],
        &[
            (PUBLIC_TRUSTED_PROXIES, "0"),
            (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
        ][..],
        &[
            (PUBLIC_TRUSTED_PROXIES, "1"),
            (PUBLIC_FORWARDED_HEADER, "not a header"),
            (PUBLIC_TRUSTED_NETWORKS, "10.0.0.0/8"),
        ][..],
        &[(PUBLIC_TRUSTED_PROXIES, "1")][..],
        &[
            (PUBLIC_TRUSTED_PROXIES, "1"),
            (PUBLIC_TRUSTED_NETWORKS, " , "),
        ][..],
        &[
            (PUBLIC_TRUSTED_PROXIES, "1"),
            (PUBLIC_TRUSTED_NETWORKS, "10.0.0.1/8"),
        ][..],
    ] {
        assert!(matches!(rule(vars), Err(ServeError::Config(_))), "{vars:?}");
    }
}

#[test]
fn the_internal_listeners_from_their_variables() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
    // dummy URL that is never connected to.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!(
        "platformd-serve-vars-{}-{nanos}",
        std::process::id()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let url = dir.join("url");
    let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
        let url = url.display().to_string();
        let config = |programs: Option<&str>, compute: Option<&str>| {
            ServeConfig::from_vars(|name| match name {
                APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                    Some(url.clone())
                }
                LISTEN_PUBLIC | LISTEN_OPS => Some("127.0.0.1:0".to_owned()),
                LISTEN_PROGRAMS => programs.map(str::to_owned),
                LISTEN_COMPUTE_INTERNAL => compute.map(str::to_owned),
                _ => None,
            })
            .map(|c| (c.programs_socket, c.compute_internal))
        };
        (
            config(Some("/run/krishiv/programs.sock"), Some("127.0.0.1:7443")),
            config(Some(""), Some("")),
            config(None, None),
            config(None, Some("localhost")).err(),
            [
                config(None, Some("0.0.0.0:7443")).err(),
                config(None, Some("[::]:7443")).err(),
                config(None, Some("10.0.0.5:7443")).err(),
            ],
            config(None, Some("[::1]:7443")),
        )
    });
    // Removed before the assertions, so a failed one leaves nothing behind.
    std::fs::remove_dir_all(&dir)?;
    let (set, empty, unset, malformed, not_loopback, v6_loopback) = read?;
    assert_eq!(
        set?,
        (
            Some(PathBuf::from("/run/krishiv/programs.sock")),
            Some(SocketAddr::from(([127, 0, 0, 1], 7443)))
        )
    );
    assert_eq!(empty?, (None, None), "empty is unset");
    assert_eq!(unset?, (None, None));
    assert!(
        malformed.is_some_and(|e| e.to_string().contains(LISTEN_COMPUTE_INTERNAL)),
        "a malformed address names its variable"
    );
    for refused in not_loopback {
        assert!(
            refused.is_some_and(|e| e.to_string().contains("not a loopback address")),
            "plain HTTP off loopback is refused"
        );
    }
    assert_eq!(
        v6_loopback?.1,
        Some(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 7443)))
    );
    Ok(())
}

#[test]
fn the_program_socket_and_the_storage_root_from_their_variables()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
    // dummy URL that is never connected to.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!(
        "platformd-serve-vars-{}-{nanos}",
        std::process::id()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let url = dir.join("url");
    let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
        let url = url.display().to_string();
        let config = |programs: Option<&str>, root: Option<&str>| {
            ServeConfig::from_vars(|name| match name {
                APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                    Some(url.clone())
                }
                LISTEN_PUBLIC | LISTEN_OPS => Some("127.0.0.1:0".to_owned()),
                LISTEN_PROGRAMS => programs.map(str::to_owned),
                STORAGE_ROOT => root.map(str::to_owned),
                _ => None,
            })
        };
        let socket = |programs| config(programs, None).map(|c| c.programs_socket);
        let root = |root| config(None, Some(root)).map(|c| c.storage_root);
        (
            (
                socket(Some("/run/krishiv/programs.sock")),
                socket(Some("")),
                socket(None),
            ),
            (
                root("file:///var/lib/krishiv/lake/"),
                root(""),
                root("s3://bucket/lake/"),
                [
                    root("file:///srv/lake,1/"),
                    root("file:///srv/<member-token>/"),
                ],
            ),
        )
    });
    // Removed before the assertions, so a failed one leaves nothing behind.
    std::fs::remove_dir_all(&dir)?;
    let ((set, empty, unset), (folder, no_root, s3, unlisted)) = read?;
    assert_eq!(set?, Some(PathBuf::from("/run/krishiv/programs.sock")));
    assert_eq!(empty?, None, "empty is unset");
    assert_eq!(unset?, None);
    assert_eq!(
        folder?.map(|r| r.url().to_owned()).as_deref(),
        Some("file:///var/lib/krishiv/lake/")
    );
    assert_eq!(no_root?, None, "empty is unset");
    assert!(
        matches!(&s3, Err(ServeError::Config(e)) if e.contains(STORAGE_ROOT)),
        "{s3:?}"
    );
    // A member's `allowedRoots` names a folder under the root: refused at the start, naming the variable,
    // not at each compute start.
    for refused in unlisted {
        assert!(
            matches!(&refused, Err(ServeError::Config(e)) if e.contains(STORAGE_ROOT)),
            "{refused:?}"
        );
    }
    Ok(())
}

fn refusal(result: Result<SocketAddr, ServeError>) -> String {
    match result {
        Err(ServeError::Config(message)) => message,
        other => format!("not a config refusal: {other:?}"),
    }
}

#[test]
fn a_plain_listener_takes_a_loopback_address_only() -> Result<(), ServeError> {
    for text in ["127.0.0.1:8470", "127.8.9.10:0", "[::1]:8470"] {
        let addr: SocketAddr = text
            .parse()
            .map_err(|_| ServeError::Config(text.to_owned()))?;
        assert_eq!(
            check_plain_listener(LISTEN_PUBLIC, addr, false)?,
            addr,
            "{text}"
        );
    }
    for text in [
        "0.0.0.0:8470",
        "[::]:8470",
        "192.168.1.20:8470",
        "10.0.0.5:80",
        "[fe80::1]:8470",
    ] {
        let addr: SocketAddr = text
            .parse()
            .map_err(|_| ServeError::Config(text.to_owned()))?;
        let message = refusal(check_plain_listener(LISTEN_PUBLIC, addr, false));
        assert!(
            message.starts_with(&format!(
                "{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_PUBLIC}: `{addr}`"
            )),
            "{text}: {message}"
        );
    }
    let ops: SocketAddr = "0.0.0.0:8471"
        .parse()
        .map_err(|_| ServeError::Config(String::new()))?;
    assert!(
        refusal(check_plain_listener(LISTEN_OPS, ops, false))
            .starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_OPS}:"))
    );
    Ok(())
}

#[test]
fn an_ipv4_mapped_address_is_refused_even_with_the_compose_variable() -> Result<(), ServeError> {
    for text in ["[::ffff:127.0.0.1]:8470", "[::ffff:10.0.0.5]:8470"] {
        let addr: SocketAddr = text
            .parse()
            .map_err(|_| ServeError::Config(text.to_owned()))?;
        for published in [false, true] {
            let message = refusal(check_plain_listener(LISTEN_PUBLIC, addr, published));
            assert!(
                message.starts_with(&format!("{LISTEN_MAPPED_ADDRESS}: {LISTEN_PUBLIC}:")),
                "{text} {published}: {message}"
            );
        }
    }
    Ok(())
}

/// The compute-internal listener gives a mapped loopback address the same named refusal as a public listener,
/// and takes the IPv4 and IPv6 loopback addresses.
#[test]
fn the_compute_internal_listener_refuses_a_mapped_address_by_name() -> Result<(), ServeError> {
    let parse = |text: &str| {
        text.parse::<SocketAddr>()
            .map_err(|_| ServeError::Config(text.to_owned()))
    };
    for text in ["[::ffff:127.0.0.1]:8472", "[::ffff:10.0.0.5]:8472"] {
        let message = refusal(check_compute_internal(parse(text)?));
        assert!(
            message.starts_with(&format!(
                "{LISTEN_MAPPED_ADDRESS}: {LISTEN_COMPUTE_INTERNAL}:"
            )),
            "{text}: {message}"
        );
    }
    for text in ["127.0.0.1:8472", "[::1]:8472"] {
        assert_eq!(check_compute_internal(parse(text)?)?, parse(text)?);
    }
    Ok(())
}

#[test]
fn the_compose_variable_lets_a_container_address_bind() -> Result<(), ServeError> {
    for text in [
        "0.0.0.0:8470",
        "[::]:8471",
        "172.18.0.3:8470",
        "127.0.0.1:8470",
    ] {
        let addr: SocketAddr = text
            .parse()
            .map_err(|_| ServeError::Config(text.to_owned()))?;
        assert_eq!(
            check_plain_listener(LISTEN_PUBLIC, addr, true)?,
            addr,
            "{text}"
        );
    }
    let var = |value: Option<&'static str>| {
        move |name: &str| {
            (name == CONTAINER_PUBLISHED_ON_LOOPBACK)
                .then_some(value)
                .flatten()
                .map(str::to_owned)
        }
    };
    assert!(!published_on_loopback(var(None))?);
    assert!(!published_on_loopback(var(Some("")))?, "empty is unset");
    assert!(published_on_loopback(var(Some("1")))?);
    for other in ["0", "true", "yes", " 1"] {
        assert!(
            matches!(published_on_loopback(var(Some(other))), Err(ServeError::Config(m)) if m.starts_with(CONTAINER_PUBLISHED_ON_LOOPBACK)),
            "{other:?}"
        );
    }
    Ok(())
}

#[test]
fn from_vars_refuses_a_plain_public_bind_off_loopback() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    // A test-only scratch directory, created exclusively (0700); its dummy URL is never connected to.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!(
        "platformd-serve-bind-{}-{nanos}",
        std::process::id()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let url = dir.join("url");
    let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
        let url = url.display().to_string();
        let config = |public: &str, ops: &str, published: Option<&str>| {
            ServeConfig::from_vars(|name| match name {
                APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                    Some(url.clone())
                }
                LISTEN_PUBLIC => Some(public.to_owned()),
                LISTEN_OPS => Some(ops.to_owned()),
                CONTAINER_PUBLISHED_ON_LOOPBACK => published.map(str::to_owned),
                _ => None,
            })
            .map(|c| (c.public.to_string(), c.ops.to_string()))
            .map_err(|e| e.to_string())
        };
        [
            config("127.0.0.1:8470", "[::1]:8471", None),
            config("0.0.0.0:8470", "127.0.0.1:8471", None),
            config("127.0.0.1:8470", "0.0.0.0:8471", None),
            config("0.0.0.0:8470", "0.0.0.0:8471", Some("1")),
            config("0.0.0.0:8470", "0.0.0.0:8471", Some("yes")),
            config("localhost:8470", "127.0.0.1:8471", None),
        ]
    });
    std::fs::remove_dir_all(&dir)?;
    let [loopback, public, ops, compose, bad, name] = read?;
    assert_eq!(
        loopback,
        Ok(("127.0.0.1:8470".to_owned(), "[::1]:8471".to_owned()))
    );
    assert!(
        public.is_err_and(|m| m.starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_PUBLIC}:")))
    );
    assert!(ops.is_err_and(|m| m.starts_with(&format!("{PUBLIC_BIND_NEEDS_TLS}: {LISTEN_OPS}:"))));
    assert_eq!(
        compose,
        Ok(("0.0.0.0:8470".to_owned(), "0.0.0.0:8471".to_owned()))
    );
    assert!(bad.is_err_and(|m| m.starts_with(CONTAINER_PUBLISHED_ON_LOOPBACK)));
    assert!(name.is_err_and(|m| m.starts_with(&format!("{LISTEN_NOT_IP}: {LISTEN_PUBLIC}:"))));
    Ok(())
}

/// The config `from_vars` reads with the four URL files at a dummy URL, both listeners and `extra`.
fn config_with(
    extra: &[(&str, &str)],
) -> Result<Result<ServeConfig, ServeError>, Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    // A test-only scratch directory, created exclusively (0700, failing on an existing name); it holds a
    // dummy URL that is never connected to.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!(
        "platformd-serve-egress-{}-{nanos}",
        std::process::id()
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let url = dir.join("url");
    let read = std::fs::write(&url, "postgres://u:p@127.0.0.1:5432/db\n").map(|()| {
        let url = url.display().to_string();
        let given = |name: &str| extra.iter().find(|(n, _)| *n == name);
        ServeConfig::from_vars(|name| match name {
            APP_URL_FILE | XORG_URL_FILE | POSITION_URL_FILE | HOUSEKEEPING_URL_FILE => {
                Some(url.clone())
            }
            LISTEN_PUBLIC | LISTEN_OPS if given(name).is_none() => Some("127.0.0.1:0".to_owned()),
            _ => given(name).map(|(_, v)| (*v).to_owned()),
        })
    });
    std::fs::remove_dir_all(&dir)?;
    Ok(read?)
}

/// A database file whose URL does not parse stops the start with the variable and the path; the text, which may hold a
/// password, is in neither the message nor the `Debug` output.
#[test]
fn a_database_file_with_a_broken_url_is_named_and_never_quoted()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("url");
    std::fs::write(&file, "postgres://u:hunter2@[db.example/krishiv\n")?;
    let path = file.display().to_string();
    let refused = database_url(|_| Some(path.clone()), APP_URL_FILE);
    let Err(ServeError::Config(text)) = &refused else {
        return Err("a broken URL was read as one".into());
    };
    assert!(
        text.starts_with(&format!("{APP_URL_FILE}: {path} ")),
        "{text}"
    );
    for shown in [text.clone(), format!("{refused:?}")] {
        assert!(!shown.contains("hunter2"), "{shown}");
    }
    Ok(())
}

/// An empty value is unset, as a shell's `KRISHIV_CONSOLE_DIR=` means: not a directory named "".
#[test]
fn an_empty_path_variable_is_unset() -> Result<(), Box<dyn std::error::Error>> {
    let paths = |value: &str| -> Result<_, Box<dyn std::error::Error>> {
        let config = config_with(&[
            (CONSOLE_DIR, value),
            (LISTEN_PROGRAMS, value),
            (SAMPLES_DIR, value),
            (MCP_SPOOL_DIR, value),
        ])??;
        Ok([
            config.console_dir,
            config.programs_socket,
            config.samples_dir,
            config.mcp_spool_dir,
        ])
    };
    assert_eq!(paths("")?, [None, None, None, None]);
    let given = Some(std::path::PathBuf::from("/srv/krishiv"));
    assert_eq!(
        paths("/srv/krishiv")?,
        [given.clone(), given.clone(), given.clone(), given]
    );
    Ok(())
}

#[tokio::test]
async fn the_sign_in_routes_get_the_outbound_oidc_client() -> Result<(), Box<dyn std::error::Error>>
{
    use krishiv_platform_identity::oidc_sign_in::{OidcClient as _, OidcClientError};
    use krishiv_platform_outbound::{EGRESS_CELL_RANGES, EGRESS_PRIVATE_HOSTS};

    let unset = config_with(&[])??;
    assert_eq!(unset.egress, Egress::default());
    let config = config_with(&[
        (EGRESS_CELL_RANGES, "10.20.0.0/16"),
        (EGRESS_PRIVATE_HOSTS, "IdP.Corp.Example"),
    ])??;
    assert_eq!(config.egress.allow_private_hosts, ["idp.corp.example"]);
    let bad = config_with(&[(EGRESS_CELL_RANGES, "10.20.0.0")])?;
    assert!(
        matches!(&bad, Err(ServeError::Config(text)) if text.contains(EGRESS_CELL_RANGES)),
        "{bad:?}"
    );

    // The served client judges the address (a refusal, before any connection); the state's default
    // `NoOidcClient` would answer "cannot be reached" for every issuer instead.
    let client = oidc_client(&config, Arc::new(SystemClock))?;
    for issuer in [
        "https://127.0.0.1",
        "https://10.20.0.5",
        "http://idp.corp.example",
    ] {
        let answer = client.authorization_endpoint(issuer).await;
        assert!(
            matches!(answer, Err(OidcClientError::Refused(_))),
            "{issuer}: {answer:?}"
        );
    }

    // A secrets directory that does not exist is refused at start, naming the variable.
    use krishiv_platform_identity::secret_ref::SECRETS_DIR;
    let missing = config_with(&[(SECRETS_DIR, "/nonexistent/krishiv-oidc-secrets")])??;
    let refused = oidc_client(&missing, Arc::new(SystemClock));
    assert!(
        matches!(&refused, Err(ServeError::Config(text)) if text.contains(SECRETS_DIR)),
        "{:?}",
        refused.as_ref().err()
    );
    // `start` says so before it reaches the store, which nothing answers for here.
    let started = start(&missing).await;
    assert!(
        matches!(&started, Err(ServeError::Config(text)) if text.contains(SECRETS_DIR)),
        "{:?}",
        started.as_ref().err()
    );
    let present = config_with(&[(SECRETS_DIR, "/")])??;
    assert!(oidc_client(&present, Arc::new(SystemClock)).is_ok());
    Ok(())
}

#[test]
fn docker_sandboxes_of_several_people_are_kept_off_this_machine_s_ports()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::sandbox_docker::{
        DOCKER_AGENT, DOCKER_CONNECT, DOCKER_HELPER, DOCKER_PROBE_IMAGE, DOCKER_PROXY_IMAGE,
        DOCKER_PROXY_PROGRAM, DOCKER_SOCKET,
    };
    use crate::sandbox_loop::{SINGLE_PERSON, SandboxSettings};

    let image = format!("reg/sbx@sha256:{}", "0".repeat(64));
    let docker = [
        (DOCKER_SOCKET, "/run/docker.sock"),
        (DOCKER_AGENT, "/opt/sandboxd"),
        (DOCKER_HELPER, "/opt/files"),
        (DOCKER_PROBE_IMAGE, image.as_str()),
        (DOCKER_PROXY_IMAGE, image.as_str()),
        (DOCKER_PROXY_PROGRAM, "/usr/local/bin/proxy"),
        (DOCKER_CONNECT, "10.0.0.5:15002"),
    ];
    let wall_ports = |more: &[(&str, &str)]| {
        let extra: Vec<_> = docker.iter().chain(more).copied().collect();
        config_with(&extra).map(|config| {
            config.map(|config| match config.sandboxes {
                Some(SandboxSettings::Docker(docker)) => Some(docker.wall_ports),
                _ => None,
            })
        })
    };
    let listeners = [
        (LISTEN_PUBLIC, "127.0.0.1:8470"),
        (LISTEN_OPS, "127.0.0.1:8471"),
    ];
    assert_eq!(wall_ports(&listeners)??, Some(vec![5432, 8470, 8471]));
    assert_eq!(wall_ports(&[(SINGLE_PERSON, "true")])??, Some(Vec::new()));
    // A port the system picks cannot be checked.
    assert!(matches!(wall_ports(&[])?, Err(ServeError::Config(text)) if text.contains("port 0")));
    Ok(())
}

/// Members that are to ask `platformd` need its listener: `from_vars` refuses the start without one, and [`start`]
/// refuses the same config built by hand before it reaches the store.
#[tokio::test]
async fn members_that_ask_without_a_listener_refuse_the_start()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::compute_loop::{
        LOCAL_ENGINE, LOCAL_ENGINE_ACCESS_CHECK, LOCAL_ENGINE_MEMBER_ID, LOCAL_ENGINE_VERSION,
        LOCAL_PORTS, LOCAL_ROOT,
    };
    let refused = |e: &ServeError| {
        matches!(e, ServeError::Config(text)
            if text.contains(LOCAL_ENGINE_ACCESS_CHECK) && text.contains(LISTEN_COMPUTE_INTERNAL))
    };
    let mut vars = vec![
        (LOCAL_ENGINE, "/bin/krishiv"),
        (LOCAL_ENGINE_VERSION, "0.3.1"),
        (LOCAL_ENGINE_MEMBER_ID, "true"),
        (LOCAL_ROOT, "/r"),
        (LOCAL_PORTS, "20000-20099"),
        (LOCAL_ENGINE_ACCESS_CHECK, "true"),
        (AUTHORITY_DIR, "/nonexistent/krishiv-authority"),
    ];
    // An empty address is no listener.
    for listener in [None, Some((LISTEN_COMPUTE_INTERNAL, ""))] {
        let mut all = vars.clone();
        all.extend(listener);
        let read = config_with(&all)?;
        assert!(
            read.as_ref().is_err_and(refused),
            "{listener:?}: {:?}",
            read.as_ref().err()
        );
    }

    vars.push((LISTEN_COMPUTE_INTERNAL, "127.0.0.1:0"));
    let mut config = config_with(&vars)??;
    config.compute_internal = None;
    let started = start(&config).await;
    assert!(
        started.as_ref().is_err_and(refused),
        "{:?}",
        started.as_ref().err()
    );
    Ok(())
}

#[test]
fn the_role_external_has_a_user_id_of_its_own() -> Result<(), Box<dyn std::error::Error>> {
    const SOCKET: (&str, &str) = (LISTEN_PROGRAMS, "/run/krishiv/internal.sock");
    let own = rustix::process::geteuid().as_raw();
    let other = own.wrapping_add(1).to_string();
    let (other, own) = (other.as_str(), own.to_string());
    assert_eq!(config_with(&[])??.external_uid, None);
    let empty = config_with(&[(PROGRAMS_EXTERNAL_UID, "")])??;
    assert_eq!(empty.external_uid, None);
    let set = config_with(&[SOCKET, (PROGRAMS_EXTERNAL_UID, other)])??;
    assert_eq!(set.external_uid, other.parse().ok());
    for refused in [
        &[SOCKET, (PROGRAMS_EXTERNAL_UID, "external")][..],
        &[SOCKET, (PROGRAMS_EXTERNAL_UID, own.as_str())],
        &[(PROGRAMS_EXTERNAL_UID, other)],
        &[
            SOCKET,
            (ROUTER_DOMAIN, "krishiv.test"),
            (PROGRAMS_ROUTER_UID, other),
            (PROGRAMS_EXTERNAL_UID, other),
        ],
    ] {
        let config = config_with(refused)?;
        assert!(
            matches!(&config, Err(ServeError::Config(text)) if text.contains(PROGRAMS_EXTERNAL_UID)),
            "{refused:?}: {config:?}"
        );
    }
    Ok(())
}

#[test]
fn the_router_settings_come_from_the_environment() -> Result<(), Box<dyn std::error::Error>> {
    let own = rustix::process::geteuid().as_raw();
    let other = own.wrapping_add(1).to_string();
    let (other, own) = (other.as_str(), own.to_string());
    let unset = config_with(&[(ROUTER_DOMAIN, "")])??;
    assert_eq!(unset.router, None);
    let tls_only = config_with(&[(ROUTER_DOMAIN, "krishiv.test")])??;
    assert_eq!(
        tls_only.router,
        Some(RouterSettings {
            domain: "krishiv.test".to_owned(),
            socket_uid: None,
        })
    );
    let both = config_with(&[
        (ROUTER_DOMAIN, "krishiv.test"),
        (LISTEN_PROGRAMS, "/run/krishiv/internal.sock"),
        (PROGRAMS_ROUTER_UID, other),
    ])??;
    assert_eq!(both.router.and_then(|r| r.socket_uid), other.parse().ok());
    for refused in [
        &[(PROGRAMS_ROUTER_UID, "router")][..],
        &[
            (ROUTER_DOMAIN, "krishiv.test"),
            (LISTEN_PROGRAMS, "/run/krishiv/internal.sock"),
            (PROGRAMS_ROUTER_UID, own.as_str()),
        ],
        &[(PROGRAMS_ROUTER_UID, other)],
        &[
            (ROUTER_DOMAIN, "krishiv.test"),
            (PROGRAMS_ROUTER_UID, other),
        ],
        &[
            (LISTEN_PROGRAMS, "/run/krishiv/internal.sock"),
            (PROGRAMS_ROUTER_UID, other),
        ],
    ] {
        let config = config_with(refused)?;
        assert!(
            matches!(&config, Err(ServeError::Config(text)) if text.contains(PROGRAMS_ROUTER_UID)),
            "{refused:?}: {config:?}"
        );
    }
    for domain in ["Krishiv.test", "krishiv.test.", " krishiv.test"] {
        let config = config_with(&[(ROUTER_DOMAIN, domain)])?;
        assert!(
            matches!(&config, Err(ServeError::Config(text)) if text.contains(ROUTER_DOMAIN)),
            "{domain:?}: {config:?}"
        );
    }
    Ok(())
}
