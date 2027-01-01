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
use platformd::serve::{
    AUTHORITY_DIR, LISTEN_COMPUTE_INTERNAL, LISTEN_PROGRAMS, PROGRAMS_EXTERNAL_UID,
    check_compute_internal,
};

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

/// The lines of a service in deploy/compose/compose.yml, without its comments.
fn service(name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let compose = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/compose/compose.yml"
    ))?;
    let head = format!("  {name}:");
    let lines: Vec<String> = compose
        .lines()
        .skip_while(|l| *l != "services:")
        .skip_while(|l| *l != head)
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with("    ") || l.trim_start().starts_with('#'))
        .filter(|l| !l.is_empty() && !l.trim_start().starts_with('#'))
        .map(str::to_owned)
        .collect();
    if lines.is_empty() {
        return Err(format!("compose.yml has no service {name}").into());
    }
    Ok(lines)
}

/// platformd knows the role `external` by its user id alone, so the two numbers in the file must be one, and the
/// socket must be in the folder that both services have.
#[test]
fn compose_gives_the_role_external_its_user_and_the_socket() -> Result<(), Box<dyn Error>> {
    let vars = platformd_environment()?;
    let uid = vars
        .get(PROGRAMS_EXTERNAL_UID)
        .ok_or("platformd does not know the role external")?;
    let external = service("external")?;
    let user = external
        .iter()
        .find_map(|l| l.trim().strip_prefix("user: "))
        .ok_or("the service external has no user")?
        .trim_matches('"');
    let (user, group) = user.split_once(':').ok_or("its user has no group")?;
    assert_eq!(user, uid);
    // platformd's own, which the image runs as: its group opens the folder, its user would be platformd itself.
    assert_eq!(group, "65532");
    assert_ne!(user, "65532");

    let socket = vars.get(LISTEN_PROGRAMS).ok_or("no socket for programs")?;
    let folder = Path::new(socket)
        .parent()
        .ok_or("the socket has no folder")?;
    let folder = folder.to_str().ok_or("its folder is not text")?;
    let mount = format!("- krishiv-programs:{folder}");
    assert!(service("platformd")?.iter().any(|l| l.trim() == mount));
    let target = format!("target: {folder}");
    assert!(external.iter().any(|l| l.trim() == target));
    Ok(())
}

/// It connects to addresses that people type, so it has nothing of the platform's: no secret, no data, no network
/// that another service is on.
#[test]
fn compose_keeps_the_role_external_apart() -> Result<(), Box<dyn Error>> {
    let external = service("external")?;
    for key in [
        "secrets:",
        "environment:",
        "env_file:",
        "ports:",
        "extra_hosts:",
        "network_mode:",
    ] {
        assert!(
            !external.iter().any(|l| l.trim_start().starts_with(key)),
            "{key}"
        );
    }
    let sources: Vec<&str> = external
        .iter()
        .filter_map(|l| l.trim().strip_prefix("source: "))
        .collect();
    assert_eq!(sources, ["krishiv-programs", "./external.toml"]);
    for line in ["networks: [external]", "read_only: true", "cap_drop: [ALL]"] {
        assert!(
            external.iter().any(|l| l == &format!("    {line}")),
            "{line}"
        );
    }
    for other in ["platformd", "postgres", "minio", "migrate", "backup-worker"] {
        let lines = service(other)?;
        assert!(
            !lines.iter().any(|l| l.starts_with("    networks:")),
            "{other}"
        );
    }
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
