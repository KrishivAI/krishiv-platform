// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where the computes this install starts reach its managed tables ([`MemberStorage`]), or why they do not
//! ([`NoMemberStorage`]). The members' catalogs, the table loads and the pipelines all ask here, so none of them is
//! offered where another is not.
//!
//! - **A folder root.** A member reads and writes the files in place, whatever its engine.
//! - **A root in the object store.** A member gets a short-lived key for one table and one caller from `loadTable`
//!   ([`crate::managed`]), never the install's own key. That needs the key mode `sts`, and an engine that runs each
//!   statement as its owner (0.4.0 or later): an engine keeps the key it was given per caller, and with a member token
//!   every caller is the same one. Table loads and pipelines also need a folder of this machine beside the root
//!   ([`STORAGE_LOCAL_FOLDER`](crate::managed::STORAGE_LOCAL_FOLDER)), which a `kubernetes` member does not reach.

use std::path::{Path, PathBuf};

use krishiv_platform_computes::local;

use crate::compute_loop::{Computes, LOCAL_ENGINE_PIPELINES, LOCAL_ENGINE_STATEMENTS};
use crate::compute_specs::MemberEngine;
use crate::managed::{STORAGE_ROOT, StorageRoot};
use crate::object_store::{KEY_MODE, ObjectStoreConfig, StoreKeys, URL};
use crate::serve::ServeConfig;

/// How members reach the managed storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberStorage {
    /// The root's folder, which the members read and write themselves.
    Folder(PathBuf),
    /// The object store, with a key per table and caller.
    Bucket {
        /// The folder of this machine for pipelines and the files of table loads; `None`: there are neither.
        local_folder: Option<PathBuf>,
        /// The store's own address ([`URL`]).
        endpoint: String,
        /// Its region.
        region: String,
    },
}

/// Why members reach no managed table. Read by an administrator, in the log and on a compute's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoMemberStorage {
    /// No managed storage.
    #[error("{STORAGE_ROOT} is not set")]
    NoRoot,
    /// A root in a bucket and no store to reach it with; the start refuses this before.
    #[error("{STORAGE_ROOT} is in an object store and {URL} is not set")]
    NoStore,
    /// The store has one key for everything, which no compute is given.
    #[error(
        "the managed tables are in an object store that gives no short-lived keys: computes need {KEY_MODE}=sts"
    )]
    StaticKeys,
    /// No computes here.
    #[error("no compute engine is configured")]
    NoEngine,
    /// The engine cannot keep one caller's key from another.
    #[error(
        "managed tables in an object store need engine 0.4.0 or later with {LOCAL_ENGINE_STATEMENTS}=true and \
         {LOCAL_ENGINE_PIPELINES}=true"
    )]
    OldEngine,
}

impl NoMemberStorage {
    /// The word a compute's page shows it by; `None` where there are no managed tables or no computes to miss them.
    #[must_use]
    pub fn word(self) -> Option<&'static str> {
        match self {
            Self::StaticKeys => Some("static_keys"),
            Self::OldEngine => Some("engine_too_old"),
            Self::NoRoot | Self::NoStore | Self::NoEngine => None,
        }
    }
}

impl MemberStorage {
    /// How the members of `config`'s computes reach its managed storage.
    ///
    /// # Errors
    /// Why they do not.
    pub fn of(config: &ServeConfig) -> Result<Self, NoMemberStorage> {
        Self::decide(
            config.storage_root.as_ref(),
            config.object_store.as_ref(),
            config.computes.as_ref().map(Computes::engine),
        )
    }

    fn decide(
        root: Option<&StorageRoot>,
        object_store: Option<&ObjectStoreConfig>,
        engine: Option<&MemberEngine>,
    ) -> Result<Self, NoMemberStorage> {
        let root = root.ok_or(NoMemberStorage::NoRoot)?;
        if let Some(folder) = root.folder() {
            return Ok(Self::Folder(folder.to_owned()));
        }
        let store = object_store.ok_or(NoMemberStorage::NoStore)?;
        if matches!(store.keys, StoreKeys::Static) {
            return Err(NoMemberStorage::StaticKeys);
        }
        let engine = engine.ok_or(NoMemberStorage::NoEngine)?;
        // The pipelines setting is the one only an engine of 0.4.0 or later takes.
        if !(engine.statements && engine.pipelines) {
            return Err(NoMemberStorage::OldEngine);
        }
        Ok(Self::Bucket {
            local_folder: root
                .local_folder()
                .filter(|_| engine.backend() == local::KIND)
                .map(Path::to_owned),
            endpoint: store.endpoint.clone(),
            region: store.region.clone(),
        })
    }

    /// The folder of this machine that members and `platformd` share: pipelines keep their state in it, and a table
    /// load its source file.
    #[must_use]
    pub fn local_folder(&self) -> Option<&Path> {
        match self {
            Self::Folder(folder) => Some(folder),
            Self::Bucket { local_folder, .. } => local_folder.as_deref(),
        }
    }
}

/// `folder` as an address that ends in `/`.
pub(crate) fn folder_url(folder: &Path) -> String {
    format!("file://{}/", folder.display())
}

#[cfg(test)]
mod tests {
    use krishiv_platform_computes::backend::EngineArtifact;
    use krishiv_platform_ext::storage::policy::PolicyDialect;

    use super::*;
    use crate::object_store::StsSettings;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn engine(statements: bool, pipelines: bool) -> MemberEngine {
        MemberEngine {
            artifact: EngineArtifact::Binary("/usr/local/bin/krishiv".into()),
            version: "0.4.0".into(),
            member_id: true,
            catalogs: true,
            access_check: true,
            statements,
            pipelines,
        }
    }

    fn store(keys: StoreKeys) -> ObjectStoreConfig {
        ObjectStoreConfig {
            endpoint: "http://minio:9000".to_owned(),
            public_endpoint: Some("https://files.example".to_owned()),
            bucket: "bucket".to_owned(),
            make_bucket: false,
            region: "us-east-1".to_owned(),
            keys,
            access_key_id: "id".to_owned(),
            secret_access_key: "secret".to_owned(),
        }
    }

    fn sts() -> StoreKeys {
        StoreKeys::Sts(StsSettings {
            endpoint: "http://minio:9000".to_owned(),
            role_arn: None,
            dialect: PolicyDialect::Minio,
        })
    }

    #[test]
    fn a_folder_is_reached_in_place_by_every_engine() -> TestResult {
        let root = StorageRoot::parse("file:///var/lake/")?;
        for engine in [None, Some(engine(false, false)), Some(engine(true, true))] {
            let storage = MemberStorage::decide(Some(&root), None, engine.as_ref())?;
            assert_eq!(storage, MemberStorage::Folder("/var/lake".into()));
            assert_eq!(storage.local_folder(), Some(Path::new("/var/lake")));
        }
        assert_eq!(
            MemberStorage::decide(None, None, Some(&engine(true, true))),
            Err(NoMemberStorage::NoRoot)
        );
        Ok(())
    }

    #[test]
    fn a_bucket_is_reached_at_the_stores_own_address_without_its_key() -> TestResult {
        let bare = StorageRoot::parse("s3://bucket/lake/")?;
        let both = bare.clone().with_local("file:///var/local/")?;
        let store = store(sts());
        for (root, folder) in [(&bare, None), (&both, Some(Path::new("/var/local")))] {
            let storage =
                MemberStorage::decide(Some(root), Some(&store), Some(&engine(true, true)))?;
            assert_eq!(storage.local_folder(), folder);
            let MemberStorage::Bucket { endpoint, .. } = &storage else {
                return Err("in a bucket".into());
            };
            assert_eq!(endpoint, "http://minio:9000");
            assert!(!format!("{storage:?}").contains("secret"), "{storage:?}");
        }
        let image = MemberEngine {
            artifact: EngineArtifact::Image("krishiv:0.4.0".into()),
            ..engine(true, true)
        };
        assert_eq!(
            MemberStorage::decide(Some(&both), Some(&store), Some(&image))?.local_folder(),
            None,
            "a pod does not see a folder of this machine"
        );
        Ok(())
    }

    #[test]
    fn a_bucket_without_short_lived_keys_or_with_an_older_engine_says_so() -> TestResult {
        let root = StorageRoot::parse("s3://bucket/lake/")?;
        let decide = |keys, engine: Option<MemberEngine>| {
            MemberStorage::decide(Some(&root), Some(&store(keys)), engine.as_ref())
        };
        let refused = decide(StoreKeys::Static, Some(engine(true, true)));
        assert_eq!(refused, Err(NoMemberStorage::StaticKeys));
        assert!(
            NoMemberStorage::StaticKeys
                .to_string()
                .contains("KRISHIV_OBJECT_STORE_KEY_MODE=sts")
        );
        assert_eq!(NoMemberStorage::StaticKeys.word(), Some("static_keys"));
        assert_eq!(NoMemberStorage::OldEngine.word(), Some("engine_too_old"));
        assert_eq!(NoMemberStorage::NoRoot.word(), None);
        for old in [
            engine(false, false),
            engine(true, false),
            engine(false, true),
        ] {
            assert_eq!(decide(sts(), Some(old)), Err(NoMemberStorage::OldEngine));
        }
        assert_eq!(decide(sts(), None), Err(NoMemberStorage::NoEngine));
        assert_eq!(
            MemberStorage::decide(Some(&root), None, None),
            Err(NoMemberStorage::NoStore)
        );
        Ok(())
    }
}
