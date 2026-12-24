// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `StorageBackend` suite on the `folder` backend (key mode `none`), and isolation test 11 on it.

use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext_tests::suite::{
    Fixture, caller_binding, list_delete_copy, read_and_put_new, staging_request, stat_exact_key,
    uploads,
};
use krishiv_platform_ext_tests::{Error, ensure};

/// A fresh folder under the system temp folder, removed on drop.
struct Root(std::path::PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let nanos = jiff::Timestamp::now().as_nanosecond().unsigned_abs();
        Self(
            std::env::temp_dir().join(format!("krishiv-ext-{name}-{}-{nanos}", std::process::id())),
        )
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Fixture for Root {
    async fn put(&self, key: &str, body: &[u8]) -> Result<(), Error> {
        let path = self.0.join(key);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, body)?;
        Ok(())
    }
}

#[tokio::test]
async fn folder_passes_the_suite() -> Result<(), Error> {
    let root = Root::new("suite");
    list_delete_copy(&FolderBackend::new(&root.0), &root).await?;
    read_and_put_new(&FolderBackend::new(&root.0), &root).await?;
    stat_exact_key(&FolderBackend::new(&root.0), &root, false).await?;
    uploads(&FolderBackend::new(&root.0), false).await
}

/// A folder has no HTTP endpoint, so no part URL; an aborted upload leaves no folder behind.
#[tokio::test]
async fn folder_uploads_have_no_part_url_and_leave_nothing() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{
        AccessMode, PartSpec, Prefix, StorageBackend, StorageError,
    };
    let root = Root::new("uploads");
    let backend = FolderBackend::new(&root.0);
    let staging = "o/o1/w/w1/v/v1/.staging/h1";
    let (write, key) = (
        staging_request(AccessMode::Write, staging)?,
        Prefix::key(staging)?,
    );
    let id = backend.start_upload(&write, &key).await?;
    let spec = PartSpec {
        number: 1,
        size: 1,
        checksum_sha256: "x".to_owned(),
    };
    let read = staging_request(AccessMode::Read, staging)?;
    let url = backend.read_url(&read, &key, "a", 60).await;
    ensure(
        matches!(url, Err(StorageError::Unsupported { .. })),
        format!("a folder's read URL: {url:?}"),
    )?;
    let gives = backend.gives_read_urls(&key);
    ensure(
        matches!(gives, Err(StorageError::Unsupported { .. })),
        format!("whether a folder gives read URLs: {gives:?}"),
    )?;
    let url = backend.part_url(&write, &key, &id, &spec, 60).await;
    ensure(
        matches!(url, Err(StorageError::Unsupported { .. })),
        format!("a folder's part URL: {url:?}"),
    )?;
    backend
        .put_part(&write, &key, &id, 1, b"x".to_vec())
        .await?;
    backend.abort_upload(&write, &key, &id).await?;
    let uploads = root.0.join("o/o1/w/w1/v/v1/.staging/.uploads/h1");
    ensure(
        std::fs::read_dir(&uploads)?.next().is_none(),
        "the aborted upload's folder is gone",
    )?;
    // An id this store never made names no upload.
    let foreign = backend
        .put_part(&write, &key, "../h2", 1, b"x".to_vec())
        .await;
    ensure(
        matches!(foreign, Err(StorageError::Refused { status: 404, .. })),
        format!("a foreign upload id: {foreign:?}"),
    )
}

/// A folder keeps no checksum, so its stat hashes the file: the SHA-256 always, the `ETag` its quoted hex.
#[tokio::test]
async fn folder_stat_hashes_the_file() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    let root = Root::new("stat");
    root.put("d/f", b"abc").await?;
    let got = FolderBackend::new(&root.0)
        .stat(&prefix("d/f")?)
        .await?
        .ok_or("no object at d/f")?;
    ensure(
        got.etag == "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""
            && got.checksum_sha256.as_deref()
                == Some("ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=")
            && got.version_id.is_none(),
        format!("stat of d/f: {got:?}"),
    )?;
    root.put("d/.krishiv-copy-1", b"t").await?;
    let temp = FolderBackend::new(&root.0)
        .stat(&prefix("d/.krishiv-copy-1")?)
        .await?;
    ensure(
        temp.is_none(),
        format!("stat of a temporary file: {temp:?}"),
    )
}

#[tokio::test]
async fn folder_hash_streams_the_file_within_its_bound() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{StorageBackend as _, StorageError};
    let root = Root::new("hash");
    root.put("d/f", b"abc").await?;
    let b = FolderBackend::new(&root.0);
    ensure(
        b.etag_is_content_sha256(),
        "the folder ETag is a content hash",
    )?;
    let got = b.sha256(&prefix("d/f")?, 3).await?;
    ensure(
        got[..4] == [0xba, 0x78, 0x16, 0xbf],
        format!("hash of d/f: {got:?}"),
    )?;
    let large = b.sha256(&prefix("d/f")?, 2).await;
    ensure(
        matches!(large, Err(StorageError::TooLargeToRead { max: 2, .. })),
        format!("past the bound: {large:?}"),
    )?;
    let gone = b.sha256(&prefix("d/g")?, 3).await;
    ensure(
        matches!(gone, Err(StorageError::NotFound { .. })),
        format!("a missing file: {gone:?}"),
    )
}

/// The first write makes a root that is not there, with its parents.
#[tokio::test]
async fn the_first_write_makes_the_root() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{AccessMode, Caller, StorageBackend as _};
    use krishiv_platform_ext_tests::suite::request;
    let root = Root::new("make-root");
    let b = FolderBackend::new(root.0.join("a/b"));
    let commit = request(AccessMode::Commit, Caller::CommitPath, "t")?;
    let file = prefix("t/metadata/1")?;
    b.put_new(&commit, &file, b"x".to_vec()).await?;
    ensure(b.read(&file, 1).await? == b"x", "the object differs")
}

/// A read follows no link, waits for no FIFO's writer and answers no copy's temporary file; a refused write
/// leaves no temporary file.
#[tokio::test]
async fn folder_reads_only_objects_and_a_refused_write_leaves_nothing() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{AccessMode, Caller, StorageBackend as _, StorageError};
    use krishiv_platform_ext_tests::suite::request;
    let root = Root::new("read");
    root.put("d/f", b"secret").await?;
    std::os::unix::fs::symlink(root.0.join("d/f"), root.0.join("d/link"))?;
    std::os::unix::fs::symlink(root.0.join("d"), root.0.join("way"))?;
    let b = FolderBackend::new(&root.0);
    for link in ["d/link", "way/f"] {
        let got = b.read(&prefix(link)?, 100).await;
        ensure(
            matches!(got, Err(StorageError::Io { .. })),
            format!("a read through {link}: {got:?}"),
        )?;
    }
    let temp_target = request(AccessMode::Commit, Caller::CommitPath, "t")?;
    let hidden = b
        .put_new(
            &temp_target,
            &prefix("t/metadata/.krishiv-copy-1")?,
            vec![1],
        )
        .await;
    ensure(
        matches!(hidden, Err(StorageError::InvalidPrefix { .. })),
        format!("a write to a temporary name: {hidden:?}"),
    )?;
    // A name no file can have is missing, not a failure to try again.
    let long = b
        .read(&prefix(&format!("d/{}", "n".repeat(300)))?, 100)
        .await;
    ensure(
        matches!(long, Err(StorageError::NotFound { .. })),
        format!("a read of a 300-byte name: {long:?}"),
    )?;
    root.put("d/.krishiv-copy-1", b"half").await?;
    let temp = b.read(&prefix("d/.krishiv-copy-1")?, 100).await;
    ensure(
        matches!(temp, Err(StorageError::NotFound { .. })),
        format!("a read of a temporary file: {temp:?}"),
    )?;

    root.put("t/metadata/1", b"old").await?;
    let commit = request(AccessMode::Commit, Caller::CommitPath, "t")?;
    let refused = b.put_new(&commit, &prefix("t/metadata/1")?, vec![1]).await;
    ensure(
        matches!(refused, Err(StorageError::AlreadyExists { .. })),
        format!("a write onto an object: {refused:?}"),
    )?;
    ensure(
        names(&root.0.join("t/metadata"))? == ["1"],
        "a temporary file was left",
    )
}

#[tokio::test]
async fn folder_binds_every_mode_to_its_callers() -> Result<(), Error> {
    let root = Root::new("callers");
    caller_binding(&FolderBackend::new(&root.0), "o/o1/w/w1/t/t1").await
}

#[test]
fn ensure_carries_its_message() {
    let err = ensure(false, "what was found").err().map(|e| e.to_string());
    assert_eq!(err.as_deref(), Some("what was found"));
    assert!(ensure(true, "unused").is_ok());
}

fn prefix(p: &str) -> Result<krishiv_platform_ext::storage::Prefix, Error> {
    use krishiv_platform_ext::storage::Prefix;
    Ok(if p.ends_with('/') {
        Prefix::folder(p)?
    } else {
        Prefix::key(p)?
    })
}

/// Every name directly in `dir`.
fn names(dir: &std::path::Path) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    Ok(out)
}

/// A lake under `root/lake` and a host folder `root/host` with `secret` in it, which no call may reach.
fn lake_and_host(root: &Root) -> Result<(std::path::PathBuf, std::path::PathBuf), Error> {
    let (lake, host) = (root.0.join("lake"), root.0.join("host"));
    std::fs::create_dir_all(lake.join("o/a/w/b/t"))?;
    std::fs::create_dir_all(&host)?;
    std::fs::write(host.join("secret"), b"host")?;
    Ok((lake, host))
}

#[tokio::test]
async fn folder_never_follows_a_link_when_listing() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    let root = Root::new("links-list");
    let (lake, host) = lake_and_host(&root)?;
    let b = FolderBackend::new(&lake);
    // The listed folder itself is a link.
    std::os::unix::fs::symlink(&host, lake.join("o/a/w/b/t/x"))?;
    ensure(
        b.list(&prefix("o/a/w/b/t/x/")?).await.is_err(),
        "a linked folder was listed",
    )?;
    ensure(
        b.list(&prefix("o/a/w/b/t/x/secret")?).await.is_err(),
        "a key under a linked folder was listed",
    )?;
    // A link in the middle of the prefix.
    std::fs::rename(lake.join("o/a"), root.0.join("moved"))?;
    std::os::unix::fs::symlink(root.0.join("moved"), lake.join("o/a"))?;
    ensure(
        b.list(&prefix("o/a/w/")?).await.is_err(),
        "a prefix through a link was listed",
    )?;
    std::fs::remove_file(lake.join("o/a"))?;
    std::fs::rename(root.0.join("moved"), lake.join("o/a"))?;
    // Links inside a listed folder are not objects, and a linked last component is no object either.
    std::fs::write(lake.join("o/a/w/b/t/real"), b"r")?;
    std::os::unix::fs::symlink(host.join("secret"), lake.join("o/a/w/b/t/file-link"))?;
    let listed = b.list(&prefix("o/a/w/b/")?).await?;
    let keys: Vec<&str> = listed.iter().map(|e| e.key.as_str()).collect();
    ensure(keys == ["o/a/w/b/t/real"], format!("listed {keys:?}"))?;
    ensure(
        b.list(&prefix("o/a/w/b/t/file-link")?).await?.is_empty(),
        "a linked key was listed",
    )?;
    Ok(())
}

#[tokio::test]
async fn folder_never_deletes_through_a_link() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    let root = Root::new("links-delete");
    let (lake, host) = lake_and_host(&root)?;
    let b = FolderBackend::new(&lake);
    std::os::unix::fs::symlink(&host, lake.join("o/a/w/b/t/x"))?;
    ensure(
        b.delete(&prefix("o/a/w/b/t/x/secret")?).await.is_err(),
        "a delete through a linked folder answered Ok",
    )?;
    ensure(host.join("secret").exists(), "a host file was deleted")?;
    // A linked last component: the link goes, its target stays.
    std::os::unix::fs::symlink(host.join("secret"), lake.join("o/a/w/b/t/l"))?;
    b.delete(&prefix("o/a/w/b/t/l")?).await?;
    ensure(
        !lake.join("o/a/w/b/t/l").exists(),
        "the link is still there",
    )?;
    ensure(host.join("secret").exists(), "a link's target was deleted")?;
    Ok(())
}

#[tokio::test]
async fn folder_never_copies_through_a_link() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    let root = Root::new("links-copy");
    let (lake, host) = lake_and_host(&root)?;
    let b = FolderBackend::new(&lake);
    // The source's last component is a link (a staging handle replaced by a link to a host file).
    std::fs::create_dir_all(lake.join("v/vol/.staging"))?;
    std::os::unix::fs::symlink(host.join("secret"), lake.join("v/vol/.staging/h"))?;
    ensure(
        b.copy(&prefix("v/vol/.staging/h")?, &prefix("v/vol/f")?)
            .await
            .is_err(),
        "a linked source was copied",
    )?;
    ensure(!lake.join("v/vol/f").exists(), "a target was written")?;
    // The source's folder is a link.
    std::os::unix::fs::symlink(&host, lake.join("v/vol/hostdir"))?;
    ensure(
        b.copy(&prefix("v/vol/hostdir/secret")?, &prefix("v/vol/g")?)
            .await
            .is_err(),
        "a source under a linked folder was copied",
    )?;
    // The target's folder is a link: nothing is written on the host.
    std::fs::write(lake.join("v/vol/src"), b"data")?;
    ensure(
        b.copy(&prefix("v/vol/src")?, &prefix("v/vol/hostdir/new")?)
            .await
            .is_err(),
        "a copy into a linked folder answered Ok",
    )?;
    ensure(
        names(&host)? == ["secret"],
        "something was written on the host",
    )?;
    Ok(())
}

#[tokio::test]
async fn a_failed_copy_leaves_no_object_and_no_temporary_file() -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt as _;

    use krishiv_platform_ext::storage::StorageBackend as _;
    use krishiv_platform_ext::storage::StorageError;
    let root = Root::new("copy-fail");
    let lake = root.0.join("lake");
    std::fs::create_dir_all(lake.join("d"))?;
    std::fs::write(lake.join("d/src"), b"data")?;
    std::fs::write(lake.join("d/dst"), b"old")?;
    let b = FolderBackend::new(&lake);
    // The target exists: refused, the old object kept, no temporary file left behind.
    let refused = b.copy(&prefix("d/src")?, &prefix("d/dst")?).await;
    ensure(
        matches!(refused, Err(StorageError::AlreadyExists { .. })),
        format!("an existing target answered {refused:?}"),
    )?;
    ensure(
        std::fs::read(lake.join("d/dst"))? == b"old",
        "the target changed",
    )?;
    ensure(
        names(&lake.join("d"))? == ["dst", "src"],
        "a temporary file was left",
    )?;
    // The target's folder cannot be written: refused, nothing made.
    std::fs::create_dir_all(lake.join("ro"))?;
    std::fs::set_permissions(lake.join("ro"), std::fs::Permissions::from_mode(0o555))?;
    let failed = b.copy(&prefix("d/src")?, &prefix("ro/x")?).await;
    std::fs::set_permissions(lake.join("ro"), std::fs::Permissions::from_mode(0o755))?;
    ensure(
        failed.is_err(),
        "a copy into a read-only folder answered Ok",
    )?;
    ensure(
        names(&lake.join("ro"))?.is_empty(),
        "a file was left in the read-only folder",
    )?;
    // A source that is a folder is refused with the source's key.
    let folder = b.copy(&prefix("d")?, &prefix("e")?).await;
    ensure(
        matches!(&folder, Err(StorageError::Io { key, .. }) if key == "d"),
        format!("a folder as source answered {folder:?}"),
    )?;
    // A copy that succeeds leaves only the target.
    b.copy(&prefix("d/src")?, &prefix("d/new")?).await?;
    ensure(
        names(&lake.join("d"))? == ["dst", "new", "src"],
        "the copy left more than its target",
    )?;
    ensure(
        std::fs::read(lake.join("d/new"))? == b"data",
        "the copy's body differs",
    )?;
    Ok(())
}

/// Fable review 991c8f5, finding 1: the walk keeps no descriptor and no stack frame per level, and refuses a
/// folder deeper than any object key can be.
#[tokio::test]
async fn folder_listing_refuses_a_tree_deeper_than_a_key() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    use krishiv_platform_ext::storage::folder::MAX_KEY_BYTES;
    let root = Root::new("deep");
    let (lake, _) = lake_and_host(&root)?;
    let b = FolderBackend::new(&lake);
    let level = "d".repeat(49);
    // A file whose key fits is listed, however many folders hold it.
    let mut shallow = lake.join("o/a/w/b/t/ok");
    for _ in 0..19 {
        shallow.push(&level);
    }
    std::fs::create_dir_all(&shallow)?;
    std::fs::write(shallow.join("f"), b"f")?;
    let listed = b.list(&prefix("o/a/w/b/t/ok/")?).await?;
    ensure(listed.len() == 1, format!("the deep file: {listed:?}"))?;
    ensure(listed[0].key.len() <= MAX_KEY_BYTES, "its key fits")?;
    // A folder past the key limit is refused, not walked.
    let mut deep = lake.join("o/a/w/b/t/deep");
    for _ in 0..22 {
        deep.push(&level);
    }
    std::fs::create_dir_all(&deep)?;
    let r = b.list(&prefix("o/a/w/b/t/deep/")?).await;
    ensure(
        r.is_err(),
        format!("a tree past {MAX_KEY_BYTES} bytes: {r:?}"),
    )?;
    // A folder whose key fits holding a file whose key does not (nit).
    let mut edge = lake.join("o/a/w/b/t/edge");
    for _ in 0..19 {
        edge.push(&level);
    }
    std::fs::create_dir_all(&edge)?;
    std::fs::write(edge.join("n".repeat(70)), b"f")?;
    let r = b.list(&prefix("o/a/w/b/t/edge/")?).await;
    ensure(
        r.is_err(),
        format!("a file key past {MAX_KEY_BYTES} bytes: {r:?}"),
    )?;
    Ok(())
}

/// Fable review 991c8f5, finding 2: a FIFO at the source name is refused at once instead of holding a blocking
/// thread until a writer opens it.
#[tokio::test]
async fn folder_copy_refuses_a_fifo_source_at_once() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    let root = Root::new("fifo");
    let (lake, _) = lake_and_host(&root)?;
    std::fs::create_dir_all(lake.join("v/vol/.staging"))?;
    let fifo = lake.join("v/vol/.staging/h");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    ensure(made.success(), "mkfifo")?;
    let b = FolderBackend::new(&lake);
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        b.copy(&prefix("v/vol/.staging/h")?, &prefix("v/vol/f")?),
    )
    .await
    .map_err(|_| "the copy of a FIFO waited for a writer")?;
    ensure(r.is_err(), format!("a FIFO source was copied: {r:?}"))?;
    ensure(!lake.join("v/vol/f").exists(), "no target")?;
    Ok(())
}

/// Sets `path`'s modification time to `secs` seconds since the epoch.
fn age(path: &std::path::Path, secs: u64) -> Result<(), Error> {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    std::fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(when)?;
    Ok(())
}

/// ST-T4 part 1 (nit): a crash between a copy's create and its unlink leaves a temporary file that `list`
/// hides; the sweep removes those older than a day, keeps younger ones and every object, and never touches a
/// link or what it points at.
#[tokio::test]
async fn the_sweep_removes_only_day_old_temporary_files() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    use krishiv_platform_ext::storage::folder::{Sweep, TEMP_MAX_AGE, TEMP_PREFIX};
    let root = Root::new("sweep");
    let (lake, host) = lake_and_host(&root)?;
    let now = jiff::Timestamp::from_second(2_000_000_000)?;
    let now_secs = 2_000_000_000_u64;
    let old = now_secs - TEMP_MAX_AGE.as_secs() - 1;
    let young = now_secs - TEMP_MAX_AGE.as_secs() + 60;
    let stale = [
        lake.join(format!("{TEMP_PREFIX}1-1-0")),
        lake.join(format!("o/a/w/b/t/{TEMP_PREFIX}1-2-0")),
    ];
    let fresh = lake.join(format!("o/a/{TEMP_PREFIX}1-3-0"));
    let object = lake.join("o/a/w/b/t/part-0");
    for p in stale.iter().chain([&fresh, &object]) {
        std::fs::write(p, b"x")?;
        age(p, old)?;
    }
    age(&fresh, young)?;
    // A link with a temporary name, to an old host file: neither is removed.
    age(&host.join("secret"), old)?;
    std::os::unix::fs::symlink(
        host.join("secret"),
        lake.join(format!("o/{TEMP_PREFIX}1-4-0")),
    )?;
    // And a linked folder holding an old temporary file: not walked.
    std::fs::write(host.join(format!("{TEMP_PREFIX}1-5-0")), b"x")?;
    age(&host.join(format!("{TEMP_PREFIX}1-5-0")), old)?;
    std::os::unix::fs::symlink(&host, lake.join("o/a/w/linked"))?;

    let b = FolderBackend::new(&lake);
    let listed = b.list(&prefix("o/")?).await?;
    let sweep = b.sweep_temp(None, now).await?;
    ensure(
        sweep
            == Sweep {
                removed: 2,
                kept: 1,
                skipped: 0,
            },
        format!("the sweep answered {sweep:?}"),
    )?;
    for p in &stale {
        ensure(!p.exists(), format!("{} was kept", p.display()))?;
    }
    ensure(fresh.exists(), "a young temporary file was removed")?;
    ensure(object.exists(), "an object was removed")?;
    ensure(
        host.join("secret").exists() && host.join(format!("{TEMP_PREFIX}1-5-0")).exists(),
        "the sweep reached through a link",
    )?;
    ensure(
        lake.join(format!("o/{TEMP_PREFIX}1-4-0"))
            .symlink_metadata()
            .is_ok(),
        "the sweep removed a link",
    )?;
    ensure(
        b.list(&prefix("o/")?).await? == listed,
        "the sweep changed the listing",
    )?;
    // A second sweep finds nothing old.
    ensure(
        b.sweep_temp(None, now).await?
            == Sweep {
                removed: 0,
                kept: 1,
                skipped: 0,
            },
        "a second sweep removed more",
    )?;
    Ok(())
}

#[tokio::test]
async fn the_sweep_keeps_to_its_folder() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageError;
    use krishiv_platform_ext::storage::folder::{Sweep, TEMP_PREFIX};
    let root = Root::new("sweep-under");
    let lake = root.0.join("lake");
    std::fs::create_dir_all(lake.join("a"))?;
    std::fs::create_dir_all(lake.join("b"))?;
    for d in ["a", "b"] {
        let p = lake.join(d).join(format!("{TEMP_PREFIX}1-1-0"));
        std::fs::write(&p, b"x")?;
        age(&p, 1)?;
    }
    let b = FolderBackend::new(&lake);
    let now = jiff::Timestamp::now();
    let sweep = b.sweep_temp(Some(&prefix("a/")?), now).await?;
    ensure(
        sweep
            == Sweep {
                removed: 1,
                kept: 0,
                skipped: 0,
            },
        format!("the sweep of a/ answered {sweep:?}"),
    )?;
    ensure(
        lake.join(format!("b/{TEMP_PREFIX}1-1-0")).exists(),
        "the sweep of a/ reached b/",
    )?;
    // A missing folder is nothing to sweep; an exact key is refused.
    ensure(
        b.sweep_temp(Some(&prefix("none/")?), now).await? == Sweep::default(),
        "a missing folder answered other than nothing",
    )?;
    let exact = b.sweep_temp(Some(&prefix("a/x")?), now).await;
    ensure(
        matches!(exact, Err(StorageError::WrongShape { .. })),
        format!("an exact key answered {exact:?}"),
    )?;
    Ok(())
}

/// Fable review 6feeccf, finding 1: a folder or name the sweep cannot handle is counted and gone past, never the
/// end of the sweep; the old temporary files beside it are still removed. `list` over the same tree still fails.
/// Nit: an exact key with a temporary name is not listed.
#[tokio::test]
async fn the_sweep_goes_past_what_it_cannot_handle() -> Result<(), Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    use krishiv_platform_ext::storage::folder::{Sweep, TEMP_PREFIX};
    use std::os::unix::fs::PermissionsExt as _;
    let root = Root::new("sweep-skip");
    let lake = root.0.join("lake");
    let level = "d".repeat(49);
    // A folder past the key bound, and a folder whose key fits holding a file whose key does not.
    let mut deep = lake.join("o/a/deep");
    for _ in 0..22 {
        deep.push(&level);
    }
    std::fs::create_dir_all(&deep)?;
    let mut edge = lake.join("o/a/edge");
    for _ in 0..19 {
        edge.push(&level);
    }
    std::fs::create_dir_all(&edge)?;
    std::fs::write(edge.join(format!("{TEMP_PREFIX}{}", "n".repeat(70))), b"x")?;
    // Old temporary files in sibling folders, before and after the others in any order.
    let stale = [
        lake.join(format!("o/a/{TEMP_PREFIX}1-1-0")),
        lake.join(format!("o/b/{TEMP_PREFIX}1-2-0")),
        lake.join(format!("o/z/{TEMP_PREFIX}1-3-0")),
    ];
    for p in &stale {
        std::fs::create_dir_all(p.parent().ok_or("a parent")?)?;
        std::fs::write(p, b"x")?;
        age(p, 1)?;
    }
    // A folder that cannot be read, and one that cannot be written (its old temporary file stays).
    let closed = lake.join("o/closed");
    std::fs::create_dir_all(&closed)?;
    let fixed = lake.join("o/fixed");
    std::fs::create_dir_all(&fixed)?;
    let pinned = fixed.join(format!("{TEMP_PREFIX}1-4-0"));
    std::fs::write(&pinned, b"x")?;
    age(&pinned, 1)?;
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000))?;
    std::fs::set_permissions(&fixed, std::fs::Permissions::from_mode(0o555))?;
    // As root the modes do not hold; the bound cases still run.
    let modes_hold = std::fs::read_dir(&closed).is_err();

    let b = FolderBackend::new(&lake);
    let listed = b.list(&prefix("o/")?).await;
    let sweep = b.sweep_temp(None, jiff::Timestamp::now()).await;
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755))?;
    std::fs::set_permissions(&fixed, std::fs::Permissions::from_mode(0o755))?;
    ensure(listed.is_err(), format!("list over the tree: {listed:?}"))?;
    let sweep = sweep?;
    let want = if modes_hold {
        Sweep {
            removed: 3,
            kept: 0,
            skipped: 4,
        }
    } else {
        Sweep {
            removed: 4,
            kept: 0,
            skipped: 2,
        }
    };
    ensure(
        sweep == want,
        format!("the sweep answered {sweep:?}, want {want:?}"),
    )?;
    for p in &stale {
        ensure(!p.exists(), format!("{} was kept", p.display()))?;
    }
    if modes_hold {
        ensure(pinned.exists(), "a file in a read-only folder was removed")?;
    }
    // An exact key with a temporary name is not an object (nit).
    let temp = lake.join(format!("o/b/{TEMP_PREFIX}1-5-0"));
    std::fs::write(&temp, b"x")?;
    let exact = b.list(&prefix(&format!("o/b/{TEMP_PREFIX}1-5-0"))?).await?;
    ensure(
        exact.is_empty(),
        format!("a temporary name was listed: {exact:?}"),
    )?;
    Ok(())
}

/// The folder's `ETag` of the object at `key`, as `stat` answers it (its quoted hex SHA-256).
async fn etag_of(b: &FolderBackend, key: &str) -> Result<String, Error> {
    use krishiv_platform_ext::storage::StorageBackend as _;
    Ok(b.stat(&prefix(key)?)
        .await?
        .ok_or_else(|| Error::from(format!("{key} is not there")))?
        .etag)
}

fn request(
    source: &str,
    source_etag: Option<&str>,
    target: &str,
    condition: krishiv_platform_ext::storage::TargetCondition,
) -> Result<krishiv_platform_ext::storage::CopyRequest, Error> {
    let mut r = krishiv_platform_ext::storage::CopyRequest::new(prefix(source)?, prefix(target)?);
    r.source_etag = source_etag.map(str::to_owned);
    r.target_condition = condition;
    Ok(r)
}

#[tokio::test]
async fn folder_copy_checks_the_source_etag_against_the_bytes_copied() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{StorageBackend as _, StorageError, TargetCondition};
    let root = Root::new("copy-source-etag");
    root.put("d/src", b"staged").await?;
    let b = FolderBackend::new(&root.0);
    let judged = etag_of(&b, "d/src").await?;
    // The judged object: copied, and the answer is the target's `ETag`.
    let copied = b
        .copy_with(&request(
            "d/src",
            Some(&judged),
            "d/a",
            TargetCondition::Absent,
        )?)
        .await?;
    ensure(
        copied.etag.as_deref() == Some(judged.as_str()) && copied.version_id.is_none(),
        format!("the copy answered {copied:?}"),
    )?;
    ensure(etag_of(&b, "d/a").await? == judged, "the target's ETag")?;
    // Another object at the source: refused before the target is made, no temporary file left.
    let other = b
        .copy_with(&request(
            "d/src",
            Some("\"00\""),
            "d/b",
            TargetCondition::Absent,
        )?)
        .await;
    ensure(
        matches!(&other, Err(StorageError::SourceChanged { key }) if key == "d/src"),
        format!("a changed source answered {other:?}"),
    )?;
    ensure(
        names(&root.0.join("d"))? == ["a", "src"],
        "a target or a temporary file was left",
    )?;
    // A source version is still not a folder's.
    let mut versioned = request("d/src", None, "d/c", TargetCondition::Absent)?;
    versioned.source_version = Some("v1".to_owned());
    let refused = b.copy_with(&versioned).await;
    ensure(
        matches!(refused, Err(StorageError::Unsupported { .. })),
        format!("a source version answered {refused:?}"),
    )?;
    Ok(())
}

#[tokio::test]
async fn folder_copy_replaces_only_the_named_object() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{StorageBackend as _, StorageError, TargetCondition};
    let root = Root::new("copy-target-etag");
    root.put("d/v2", b"second").await?;
    root.put("d/file", b"first").await?;
    let b = FolderBackend::new(&root.0);
    let first = etag_of(&b, "d/file").await?;
    // The target is the named object: replaced, the old bytes gone, no temporary file left.
    let copied = b
        .copy_with(&request(
            "d/v2",
            None,
            "d/file",
            TargetCondition::Etag(first.clone()),
        )?)
        .await?;
    ensure(
        std::fs::read(root.0.join("d/file"))? == b"second",
        "the target was not replaced",
    )?;
    ensure(
        copied.etag == Some(etag_of(&b, "d/file").await?),
        format!("the copy answered {copied:?}"),
    )?;
    ensure(
        names(&root.0.join("d"))? == ["file", "v2"],
        "a temporary file was left",
    )?;
    // An outside write since: refused, and the outside bytes are kept.
    root.put("d/file", b"outside").await?;
    let changed = b
        .copy_with(&request(
            "d/v2",
            None,
            "d/file",
            TargetCondition::Etag(first.clone()),
        )?)
        .await;
    ensure(
        matches!(&changed, Err(StorageError::TargetChanged { key }) if key == "d/file"),
        format!("an outside write answered {changed:?}"),
    )?;
    ensure(
        std::fs::read(root.0.join("d/file"))? == b"outside",
        "the outside write was lost",
    )?;
    ensure(
        names(&root.0.join("d"))? == ["file", "v2"],
        "a temporary file was left",
    )?;
    // The target is gone: refused, nothing made.
    let gone = b
        .copy_with(&request(
            "d/v2",
            None,
            "d/none",
            TargetCondition::Etag(first.clone()),
        )?)
        .await;
    ensure(
        matches!(gone, Err(StorageError::TargetChanged { .. })),
        format!("a missing target answered {gone:?}"),
    )?;
    ensure(
        names(&root.0.join("d"))? == ["file", "v2"],
        "something was made",
    )?;
    // A changed source over a named target: refused before the target is touched.
    let source_changed = b
        .copy_with(&request(
            "d/v2",
            Some("\"00\""),
            "d/file",
            TargetCondition::Etag(etag_of(&b, "d/file").await?),
        )?)
        .await;
    ensure(
        matches!(source_changed, Err(StorageError::SourceChanged { .. })),
        format!("a changed source answered {source_changed:?}"),
    )?;
    ensure(
        std::fs::read(root.0.join("d/file"))? == b"outside",
        "the target changed",
    )?;
    Ok(())
}

#[tokio::test]
async fn folder_copy_never_replaces_a_link_or_a_folder() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{StorageBackend as _, StorageError, TargetCondition};
    let root = Root::new("copy-target-kind");
    let (lake, host) = lake_and_host(&root)?;
    std::fs::create_dir_all(lake.join("d/sub"))?;
    std::fs::write(lake.join("d/src"), b"data")?;
    std::fs::write(host.join("secret"), b"host")?;
    std::os::unix::fs::symlink(host.join("secret"), lake.join("d/link"))?;
    let b = FolderBackend::new(&lake);
    // The link's own target's ETag: still refused, the link kept as it was.
    let host_etag = {
        let h = FolderBackend::new(&host);
        etag_of(&h, "secret").await?
    };
    for (target, what) in [("d/link", "a link"), ("d/sub", "a folder")] {
        let got = b
            .copy_with(&request(
                "d/src",
                None,
                target,
                TargetCondition::Etag(host_etag.clone()),
            )?)
            .await;
        ensure(
            matches!(got, Err(StorageError::TargetChanged { .. })),
            format!("{what} as target answered {got:?}"),
        )?;
    }
    ensure(
        std::fs::read_link(lake.join("d/link"))? == host.join("secret"),
        "the link changed",
    )?;
    ensure(lake.join("d/sub").is_dir(), "the folder changed")?;
    ensure(
        std::fs::read(host.join("secret"))? == b"host",
        "the host file changed",
    )?;
    ensure(
        names(&lake.join("d"))? == ["link", "src", "sub"],
        "a temporary file was left",
    )?;
    Ok(())
}
