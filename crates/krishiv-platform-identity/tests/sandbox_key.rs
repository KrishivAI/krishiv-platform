// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox control key's file (`sandbox_key.rs`): made once, owner-only, read back as the same key, and a file
//! that is open to others or damaged stops the start and is never replaced.

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::SystemTime;

use krishiv_platform_identity::authority::AuthorityError;
use krishiv_platform_identity::sandbox_key::{SANDBOX_KEY_FILE, SandboxControlKey};
use serde_json::Value;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An owner-only directory of its own, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-sandbox-key-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_key_is_made_once_owner_only_and_read_back() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let (made, created) = SandboxControlKey::load_or_create(&dir.0, now)?;
    assert!(created);
    let file = dir.0.join(SANDBOX_KEY_FILE);
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let (again, created) = SandboxControlKey::load_or_create(&dir.0, now)?;
    assert!(!created);
    assert_eq!(again.id(), made.id());
    assert_eq!(again.key(), made.key());
    assert_ne!(made.key().as_ref(), &[0; 32]);
    assert_eq!(fs::read_dir(&dir.0)?.count(), 1, "no temp file left");

    let text: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let key = text["key"].as_str().ok_or("no key")?;
    assert!(!format!("{made:?}").contains(key));

    let other = Dir::new()?;
    let (other, _) = SandboxControlKey::load_or_create(&other.0, now)?;
    assert_ne!(other.id(), made.id());
    assert_ne!(other.key(), made.key());
    Ok(())
}

#[test]
fn a_file_open_to_others_or_damaged_stops_the_start_and_stays() -> TestResult {
    let dir = Dir::new()?;
    let now = SystemTime::now();
    let _ = SandboxControlKey::load_or_create(&dir.0, now)?;
    let file = dir.0.join(SANDBOX_KEY_FILE);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    assert!(matches!(
        SandboxControlKey::load_or_create(&dir.0, now),
        Err(AuthorityError::Open { .. })
    ));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let good: Value = serde_json::from_slice(&fs::read(&file)?)?;
    for (field, value) in [
        ("key", Value::from("c2hvcnQ")),
        ("key", Value::from("not base64!")),
        ("version", Value::from(2)),
        ("id", Value::from("x")),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        let bad = serde_json::to_vec(&bad)?;
        fs::write(&file, &bad)?;
        let answer = SandboxControlKey::load_or_create(&dir.0, now);
        assert!(
            matches!(answer, Err(AuthorityError::Corrupt { .. })),
            "{field}: {answer:?}"
        );
        assert_eq!(fs::read(&file)?, bad);
    }
    Ok(())
}
