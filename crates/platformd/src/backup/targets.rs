// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `[backup]` of `platformd.toml`: the stores a backup may be written to. They are set on the host and nowhere else;
//! the API picks one by its name, so an admin of the console cannot send the database to a store of their own.

use std::collections::BTreeMap;

use krishiv_platform_ext::storage::{S3Store, StorageError, VendedKey};
use serde::Deserialize;

use crate::managed::is_bucket;
use crate::object_store::{
    CREDENTIALS_FILE, DEFAULT_REGION, ObjectStoreConfig, credentials, endpoint,
};
use crate::s3_transport::StoreTransport;
use crate::serve::ServeError;

/// The name of the install's own object store as a target. It is always there, and no target of the file has it.
pub const INSTALL: &str = "install";
/// The longest name of a target.
const MAX_NAME: usize = 63;

/// `[backup]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupSettings {
    /// Whether the install's own object store is on the machine of its database, so that losing the machine loses
    /// both. Nothing here can tell, so it is `true` until the admin says otherwise.
    pub install_is_same_machine: bool,
    /// The other stores, by name.
    pub targets: BTreeMap<String, Target>,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            install_is_same_machine: true,
            targets: BTreeMap::new(),
        }
    }
}

/// `[backup.targets.<name>]`: an S3-compatible bucket.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// `http(s)://host[:port]`; `http` only with `same_machine`.
    pub url: String,
    /// The bucket (path-style); it must exist.
    pub bucket: String,
    /// The region requests are signed for.
    #[serde(default = "default_region")]
    pub region: String,
    /// The file with the key, in the form of the install's own store. Only the backup worker opens it.
    pub credentials_file: String,
    /// Whether the store is on the machine of the install's database. Asked for, never guessed.
    pub same_machine: bool,
}

fn default_region() -> String {
    DEFAULT_REGION.to_owned()
}

/// A target as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetName {
    /// Its name.
    pub name: String,
    /// Whether losing the install's machine loses it as well.
    pub same_machine: bool,
}

impl BackupSettings {
    /// Checks what can be checked without the stores or their credentials files, which `serve` cannot read.
    ///
    /// # Errors
    /// The target and what is wrong with it.
    pub fn check(&self) -> Result<(), String> {
        for (name, target) in &self.targets {
            let wrong = |what: &str| Err(format!("target `{name}`: {what}"));
            if name == INSTALL {
                return wrong("the name is the install's own object store's; choose another");
            }
            let name_ok = (1..=MAX_NAME).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !name_ok {
                return wrong("a name is 1 to 63 lower-case letters, digits or `-`");
            }
            if endpoint(&target.url).is_none() {
                return wrong("url is not http(s)://host[:port]");
            }
            // A backup is encrypted, but its manifest and the store's answers are not.
            if target.url.starts_with("http://") && !target.same_machine {
                return wrong("url must be https:// unless same_machine is true");
            }
            if !is_bucket(&target.bucket) {
                return wrong("bucket is not 3 to 63 lower-case letters, digits, `-` or `.`");
            }
            if target.region.is_empty() {
                return wrong("region is empty");
            }
            if target.credentials_file.is_empty() {
                return wrong("credentials_file is empty");
            }
        }
        Ok(())
    }

    /// Every target there is: [`INSTALL`] first when the install has an object store, then the file's by name.
    #[must_use]
    pub fn names(&self, install_has_store: bool) -> Vec<TargetName> {
        let own = install_has_store.then(|| TargetName {
            name: INSTALL.to_owned(),
            same_machine: self.install_is_same_machine,
        });
        let others = self.targets.iter().map(|(name, target)| TargetName {
            name: name.clone(),
            same_machine: target.same_machine,
        });
        own.into_iter().chain(others).collect()
    }

    /// The store of the target `name`, or `None` when there is no such target. Reads the target's credentials file.
    ///
    /// # Errors
    /// [`ServeError::Config`] when the credentials file cannot be used or the store's client cannot be made.
    pub fn store(
        &self,
        name: &str,
        install: Option<&ObjectStoreConfig>,
    ) -> Result<Option<S3Store<StoreTransport>>, ServeError> {
        if name == INSTALL {
            return install.map(own_store).transpose();
        }
        let Some(target) = self.targets.get(name) else {
            return Ok(None);
        };
        let setting = format!("backup.targets.{name}");
        let address = endpoint(&target.url)
            .ok_or_else(|| ServeError::Config(format!("{setting}: url is not usable")))?;
        let key = credentials(
            &format!("{setting}.credentials_file"),
            &target.credentials_file,
        )?;
        client(&setting, &address, &target.region, &target.bucket, key).map(Some)
    }

    /// [`Self::store`] for async code: the credentials file is read on a thread that may wait.
    ///
    /// # Errors
    /// Those of [`Self::store`].
    pub async fn open(
        &self,
        name: &str,
        install: Option<&ObjectStoreConfig>,
    ) -> Result<Option<S3Store<StoreTransport>>, ServeError> {
        let (settings, name, install) = (self.clone(), name.to_owned(), install.cloned());
        tokio::task::spawn_blocking(move || settings.store(&name, install.as_ref()))
            .await
            .map_err(|e| ServeError::Config(format!("reading the store's settings: {e}")))?
    }
}

/// The installation's own store.
///
/// # Errors
/// [`ServeError::Config`] when the store's client cannot be made.
pub(super) fn own_store(own: &ObjectStoreConfig) -> Result<S3Store<StoreTransport>, ServeError> {
    let key = (own.access_key_id.clone(), own.secret_access_key.clone());
    client(
        CREDENTIALS_FILE,
        &own.endpoint,
        &own.region,
        &own.bucket,
        key,
    )
}

fn client(
    setting: &str,
    endpoint: &str,
    region: &str,
    bucket: &str,
    (access_key_id, secret_access_key): (String, String),
) -> Result<S3Store<StoreTransport>, ServeError> {
    let refused = |e: StorageError| ServeError::Config(format!("{setting}: the store: {e}"));
    let key = VendedKey {
        access_key_id,
        secret_access_key,
        session_token: None,
        expires_at: None,
    };
    let transport = StoreTransport::new()
        .map_err(|e| ServeError::Config(format!("{setting}: the store: {e}")))?;
    S3Store::new(transport, endpoint, region, bucket, "", key)
        .map(S3Store::without_public_endpoint)
        .map_err(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn parse(text: &str) -> Result<BackupSettings, String> {
        let settings: BackupSettings = toml::from_str(text).map_err(|e| e.to_string())?;
        settings.check().map(|()| settings)
    }

    fn target(name: &str, credentials_file: &str) -> String {
        format!(
            "[targets.{name}]\nurl = \"https://s3.example.com/\"\nbucket = \"krishiv-backups\"\n\
             credentials_file = \"{credentials_file}\"\nsame_machine = false\n"
        )
    }

    #[test]
    fn the_install_store_counts_as_the_same_machine_until_the_admin_says_otherwise() -> TestResult {
        let own = |same_machine| TargetName {
            name: INSTALL.to_owned(),
            same_machine,
        };
        assert_eq!(parse("")?.names(true), [own(true)]);
        assert_eq!(
            parse("install_is_same_machine = false")?.names(true),
            [own(false)]
        );
        assert!(parse("")?.names(false).is_empty());
        Ok(())
    }

    #[test]
    fn the_targets_are_named_after_the_install_store() -> TestResult {
        let settings = parse(&format!(
            "{}{}",
            target("offsite", "/k"),
            target("b2", "/k")
        ))?;
        let names: Vec<_> = settings.names(true).into_iter().map(|t| t.name).collect();
        assert_eq!(names, [INSTALL, "b2", "offsite"]);
        assert_eq!(settings.targets["b2"].region, DEFAULT_REGION);
        Ok(())
    }

    #[test]
    fn a_wrong_target_is_refused_with_its_name() {
        let good = target("offsite", "/k");
        for (text, part) in [
            (target("install", "/k"), "target `install`: the name is"),
            (target("Offsite", "/k"), "target `Offsite`: a name is"),
            (target(&"a".repeat(64), "/k"), "a name is 1 to 63"),
            (good.replace("https", "ftp"), "target `offsite`: url"),
            (
                good.replace("krishiv-backups", "K"),
                "target `offsite`: bucket",
            ),
            (target("offsite", ""), "target `offsite`: credentials_file"),
            (format!("{good}region = \"\"\n"), "target `offsite`: region"),
            (good.replace("same_machine = false", ""), "same_machine"),
            (format!("{good}secret = \"x\"\n"), "secret"),
        ] {
            let refused = parse(&text).err().unwrap_or_default();
            assert!(refused.contains(part), "{part}: {refused}");
        }
    }

    #[test]
    fn a_target_without_tls_must_be_on_the_same_machine() {
        let plain = target("offsite", "/k").replace("https", "http");
        let refused = parse(&plain).err().unwrap_or_default();
        assert!(
            refused.contains("target `offsite`: url must be https://"),
            "{refused}"
        );
        let local = plain.replace("same_machine = false", "same_machine = true");
        assert!(parse(&local).is_ok());
    }

    #[test]
    fn a_store_is_made_only_for_a_target_there_is() -> TestResult {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("key.json");
        std::fs::write(
            &file,
            r#"{"access_key_id":"id","secret_access_key":"hidden"}"#,
        )?;
        let settings = parse(&target("offsite", &file.display().to_string()))?;
        assert!(settings.store("offsite", None)?.is_some());
        assert!(settings.store("other", None)?.is_none());
        assert!(settings.store(INSTALL, None)?.is_none());

        std::fs::write(&file, r#"{"secret_access_key":"hidden"}"#)?;
        let refused = settings
            .store("offsite", None)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(
            refused.contains("backup.targets.offsite.credentials_file"),
            "{refused}"
        );
        assert!(!refused.contains("hidden"), "{refused}");
        Ok(())
    }
}
