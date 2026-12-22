// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table load's source file, from its volume to the scratch folder, with this crate's file setup.

use krishiv_platform_catalog::volumes::load_copy::{
    LoadAt, LoadCopyError, LoadSource, Pinned, bring_over, pin, remove,
};
use krishiv_platform_ext::storage::MAX_UPLOAD_BYTES;
use krishiv_platform_ext::storage::folder::scratch::ScratchFolders;

use super::*;

impl Vol {
    fn load(&self) -> LoadAt {
        LoadAt {
            org_id: self.org,
            workspace_id: self.ws,
            operation_id: Uuid::now_v7(),
        }
    }

    async fn pin<B: StorageBackend>(
        &self,
        backend: &B,
        at: &LoadAt,
        path: &str,
        version: &str,
    ) -> Result<Pinned, LoadCopyError> {
        let path = FilePath::new(path).map_err(|_| LoadCopyError::Absent)?;
        let version = VersionName::parse(version).ok_or(LoadCopyError::Absent)?;
        let source = LoadSource {
            volume_id: self.volume,
            path: &path,
            version: &version,
        };
        pin(&self.db.store, backend, at, &source).await
    }
}

fn pin_key(at: &LoadAt) -> String {
    format!(
        "o/{}/w/{}/.load/{}.pin",
        at.org_id, at.workspace_id, at.operation_id
    )
}

#[tokio::test]
async fn the_pinned_version_reaches_the_scratch_folder_whatever_is_written_after() -> TestResult {
    let (v, f, local) = (volume().await?, Folder::new(), Folder::new());
    let scratch = ScratchFolders::new(&local.root);
    // More than one ranged read.
    let bytes: Vec<u8> = (0..=250_u8).cycle().take(8 * 1024 * 1024 + 5).collect();
    let one = v.save(&f, &bytes).await?;
    let at = v.load();
    let pinned = v.pin(&f.backend, &at, "a", "s1").await?;
    assert_eq!(pinned.size, u64::try_from(bytes.len())?);
    assert!(read(&f, &pin_key(&at))?.is_some());

    v.save(&f, b"two").await?;
    v.drain(&f, one.file_id).await?;
    bring_over(&f.backend, &scratch, &at, &pinned).await?;
    assert!(read(&local, at.file()?.as_str())? == Some(bytes));
    assert_eq!(read(&f, &pin_key(&at))?, None, "the pin is removed");

    remove(&scratch, &at).await?;
    assert!(!local.root.join(at.folder()?.as_str()).exists());
    remove(&scratch, &at).await?;
    Ok(())
}

#[tokio::test]
async fn only_the_live_version_of_a_visible_file_is_pinned() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    v.save(&f, b"two").await?;
    let at = v.load();
    let refused = async |path: &str, version: &str| {
        let refused = v.pin(&f.backend, &at, path, version).await;
        refused.err().map(|e| (e.to_string(), e.class()))
    };
    let absent = Some(("no such file".to_owned(), None));
    let changed = async |version| {
        let (_, class) = refused("a", version).await?;
        class
    };
    assert_eq!(changed("s1").await, Some("KRISHIV_FILE_CHANGED"));
    for (path, version) in [("a", "s9"), ("b", "s1"), (".load/x", "s1")] {
        assert_eq!(refused(path, version).await, absent, "{path} {version}");
    }

    v.run("UPDATE volumes SET kind = 'external'").await?;
    assert_eq!(changed("s2").await, Some("KRISHIV_LOAD_SOURCE_EXTERNAL"));
    v.run("UPDATE volumes SET kind = 'managed'").await?;
    v.delete().await?;
    v.drain(&f, one.file_id).await?;
    assert_eq!(refused("a", "s2").await, absent);
    assert_eq!(read(&f, &pin_key(&at))?, None);

    // Another workspace's load does not see the volume.
    let other = LoadAt {
        workspace_id: Uuid::new_v4(),
        ..at
    };
    assert!(matches!(
        v.pin(&f.backend, &other, "a", "s2").await,
        Err(LoadCopyError::Absent)
    ));
    Ok(())
}

#[tokio::test]
async fn a_source_that_moves_is_followed_and_one_that_is_gone_has_changed() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    let one = v.save(&f, b"one").await?;
    let racing = Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Worker(one.file_id),
    };
    let at = v.load();
    v.pin(&racing, &at, "a", "s1").await?;
    assert_eq!(read(&f, &pin_key(&at))?.as_deref(), Some(&b"one"[..]));

    // Bytes that something else wrote over, or removed, under the version's key.
    f.put(PATH_KEY, b"engine")?;
    let at = v.load();
    let class = |done: Result<Pinned, LoadCopyError>| done.err().and_then(|e| e.class());
    let done = v.pin(&f.backend, &at, "a", "s1").await;
    assert_eq!(class(done), Some("KRISHIV_FILE_CHANGED"));
    f.remove(PATH_KEY)?;
    let done = v.pin(&f.backend, &at, "a", "s1").await;
    assert_eq!(class(done), Some("KRISHIV_FILE_CHANGED"));
    assert_eq!(read(&f, &pin_key(&at))?, None);
    Ok(())
}

#[tokio::test]
async fn what_the_store_says_of_the_copy_decides() -> TestResult {
    let (v, f) = (volume().await?, Folder::new());
    v.save(&f, b"one").await?;
    let with = |error| Racing {
        folder: &f,
        vol: &v,
        meanwhile: Meanwhile::Fails(error),
    };
    let at = v.load();
    let large = with(|key| StorageError::TooLargeToCopy {
        key,
        size: 6,
        max: 5,
    });
    assert!(matches!(
        v.pin(&large, &at, "a", "s1").await,
        Err(LoadCopyError::TooLarge)
    ));
    let timeout = with(|key| StorageError::WriteTimeout { key });
    let lost = with(|key| StorageError::WriteUnknown {
        source: Box::new(StorageError::WriteTimeout { key: key.clone() }),
        key,
    });
    let there = with(|key| StorageError::AlreadyExists { key });
    // The answer was lost and the copy was not made.
    assert!(matches!(
        v.pin(&lost, &at, "a", "s1").await,
        Err(LoadCopyError::Storage(StorageError::NotFound { .. }))
    ));
    // It was made: the pin is what is there.
    v.pin(&f.backend, &at, "a", "s1").await?;
    for backend in [lost, there, timeout] {
        assert_eq!(v.pin(&backend, &at, "a", "s1").await?.size, 3);
    }
    Ok(())
}

#[tokio::test]
async fn a_source_that_does_not_come_over_leaves_nothing() -> TestResult {
    let (v, f, local) = (volume().await?, Folder::new(), Folder::new());
    let scratch = ScratchFolders::new(&local.root);
    v.save(&f, b"one").await?;

    let at = v.load();
    let mut large = v.pin(&f.backend, &at, "a", "s1").await?;
    large.size = MAX_UPLOAD_BYTES + 1;
    assert!(matches!(
        bring_over(&f.backend, &scratch, &at, &large).await,
        Err(LoadCopyError::TooLarge)
    ));
    assert_eq!(read(&f, &pin_key(&at))?, None);

    // The pin is gone before it is read: the store fails, and the folder that was made goes again.
    let at = v.load();
    let pinned = v.pin(&f.backend, &at, "a", "s1").await?;
    f.remove(&pin_key(&at))?;
    assert!(matches!(
        bring_over(&f.backend, &scratch, &at, &pinned).await,
        Err(LoadCopyError::Storage(_))
    ));
    assert!(!local.root.join(at.folder()?.as_str()).exists());

    // A folder that is there is another call's, and stays.
    let at = v.load();
    let pinned = v.pin(&f.backend, &at, "a", "s1").await?;
    local.put(at.file()?.as_str(), b"theirs")?;
    assert!(matches!(
        bring_over(&f.backend, &scratch, &at, &pinned).await,
        Err(LoadCopyError::Storage(StorageError::AlreadyExists { .. }))
    ));
    assert_eq!(
        read(&local, at.file()?.as_str())?.as_deref(),
        Some(&b"theirs"[..])
    );
    Ok(())
}
