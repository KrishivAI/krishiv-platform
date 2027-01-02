// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compose install hands `platformd init` its database URL under the variable `config.rs` reads, and hands
//! `platformd serve` every setting its default compute needs (journey J6: nothing is set by hand).

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use krishiv_platform_computes::backend::EngineArtifact;
use platformd::compute_loop::{LOCAL_ENGINE_VERSION, LOCAL_LOG_WRITER, LocalComputes};
use platformd::config::DATABASE_URL_FILE;
use platformd::managed::STORAGE_ROOT;
use platformd::root_key::ROOT_KEY_FILE;
use platformd::serve::{AUTHORITY_DIR, LISTEN_COMPUTE_INTERNAL, check_compute_internal};

/// The `platformd` service's environment in deploy/compose/compose.yml.
fn platformd_environment() -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let compose = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/compose/compose.yml"
    ))?;
    Ok(compose
        .lines()
        .skip_while(|l| *l != "  platformd:")
        .skip_while(|l| *l != "    environment:")
        .skip(1)
        .take_while(|l| l.starts_with("      "))
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.trim().split_once(": "))
        .map(|(k, v)| (k.to_owned(), v.trim_matches('"').to_owned()))
        .collect())
}

#[test]
fn compose_sets_what_the_default_compute_needs() -> Result<(), Box<dyn Error>> {
    let mut vars = platformd_environment()?;
    // The image's, never the compose file's: the version names the binary the image carries.
    assert!(!vars.contains_key(LOCAL_ENGINE_VERSION), "{vars:?}");
    vars.insert(LOCAL_ENGINE_VERSION.to_owned(), "0.3.2".to_owned());

    let computes = LocalComputes::from_vars(&|name: &str| vars.get(name).cloned())?
        .ok_or("compose.yml configures no local engine")?;
    assert_eq!(
        computes.engine.artifact,
        EngineArtifact::Binary(Path::new("/usr/libexec/krishiv/krishiv").into())
    );
    // No released engine takes `krishiv.server.memberId`: set, every member ends at start with
    // `KRISHIV_UNKNOWN_CONFIG`. It turns true with the first engine release that has it.
    assert!(!computes.engine.member_id);
    assert!(computes.engine.catalogs);
    // The log writer platformd-image.sh puts in the image, so a member's logs stay in a bounded ring.
    assert_eq!(
        vars.get(LOCAL_LOG_WRITER).map(String::as_str),
        Some("/usr/libexec/krishiv/krishiv-logwriter")
    );
    assert_eq!(
        computes.local.log_writer.as_deref(),
        Some(Path::new("/usr/libexec/krishiv/krishiv-logwriter"))
    );
    assert!(computes.local.host.is_loopback());
    // That loopback is the container's, so no address is offered to clients.
    assert_eq!(computes.local.advertised_host, None);
    // The compute-internal listener's port is not one a member can take.
    let internal = check_compute_internal(
        vars.get(LISTEN_COMPUTE_INTERNAL)
            .ok_or("no compute-internal listener")?
            .parse()?,
    )?;
    assert!(!computes.local.ports.contains(&internal.port()));
    // The keys and the members' folders are on the volume, beside the managed storage.
    let volume = Path::new("/var/lib/krishiv");
    let authority = vars.get(AUTHORITY_DIR).ok_or("no authority folder")?;
    assert!(Path::new(authority).starts_with(volume));
    let root_key = vars.get(ROOT_KEY_FILE).ok_or("no root key file")?;
    assert!(Path::new(root_key).starts_with(volume));
    assert!(computes.local.root.starts_with(volume));
    assert!(
        vars.get(STORAGE_ROOT)
            .is_some_and(|r| r.starts_with("file:///var/lib/krishiv/"))
    );
    Ok(())
}

#[test]
fn compose_mounts_no_docker_socket() -> Result<(), Box<dyn Error>> {
    let compose = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/compose/compose.yml"
    ))?;
    assert!(!compose.contains("docker.sock"));
    Ok(())
}

#[test]
fn compose_sets_the_database_variable_init_reads() -> Result<(), Box<dyn Error>> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/compose/compose.yml"
    );
    let compose = std::fs::read_to_string(path)?;
    let line = format!("{DATABASE_URL_FILE}: /run/secrets/database_xorg_url");
    assert!(
        compose.lines().any(|l| l.trim() == line),
        "deploy/compose/compose.yml does not set `{line}`"
    );
    Ok(())
}
