// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the folder store.

use rustix::fs::FlockOperation;

use super::*;
use crate::storage::{AccessMode, Caller};

/// Runs `hook` at every [`stop::Point`] that this thread reaches.
fn set_hook(hook: impl FnMut(stop::Point) + 'static) {
    stop::HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
}

/// `make_folder` makes a workspace's folder and its parents, leaves an existing one, refuses an exact key, and
/// never goes through a symbolic link or a file below the root.
#[tokio::test]
async fn make_folder_makes_the_folder_and_never_follows_a_link() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
    // decision reads it.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-mkfolder-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.join("root"));
    let ws = Prefix::folder("o/a/w/b/")?;
    store.make_folder(&ws).await?;
    assert!(dir.join("root/o/a/w/b").is_dir(), "made, the root too");
    store.make_folder(&ws).await?;
    assert!(
        dir.join("root/o/a/w/b").is_dir(),
        "an existing folder stays"
    );
    assert!(matches!(
        store.make_folder(&Prefix::key("o/a/w/c")?).await,
        Err(StorageError::WrongShape { .. })
    ));
    let outside = dir.join("outside");
    std::fs::create_dir_all(&outside).map_err(io("outside"))?;
    std::os::unix::fs::symlink(&outside, dir.join("root/o/a/w/link")).map_err(io("link"))?;
    assert!(matches!(
        store.make_folder(&Prefix::folder("o/a/w/link/x/")?).await,
        Err(StorageError::Io { .. })
    ));
    assert!(!outside.join("x").exists(), "nothing made through the link");
    std::fs::write(dir.join("root/o/a/w/file"), b"").map_err(io("file"))?;
    assert!(matches!(
        store.make_folder(&Prefix::folder("o/a/w/file/")?).await,
        Err(StorageError::Io { .. })
    ));
    std::fs::remove_dir_all(&dir).map_err(io("cleanup"))?;
    Ok(())
}

/// A failure after the name is made leaves the write unknown, not refused.
#[test]
fn a_failure_after_the_link_is_unknown() {
    let got = settled("t/k", Err(Errno::IO));
    assert!(
        matches!(&got, Err(e @ StorageError::WriteUnknown { .. }) if e.write_is_unknown()),
        "{got:?}"
    );
    assert!(settled("t/k", Ok(())).is_ok());
}

/// A folder store over `o/a/w/b/v/v1/`, with `x` holding "last 14" and two staged versions of it.
struct Volume {
    root: PathBuf,
    target: Prefix,
}

impl Volume {
    fn new() -> Result<Self, StorageError> {
        // A test-only scratch folder, created exclusively (0700); no security decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let root = std::env::temp_dir().join(format!("krishiv-copy-over-{}", temp_name()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&root)
            .map_err(io("root"))?;
        std::fs::create_dir_all(root.join("o/a/w/b/v/v1/.staging")).map_err(io("root"))?;
        let volume = Self {
            target: Prefix::key("o/a/w/b/v/v1/x")?,
            root,
        };
        for (name, bytes) in [
            ("x", "last 14"),
            (".staging/first", "first"),
            (".staging/second", "last 15"),
        ] {
            std::fs::write(volume.folder().join(name), bytes).map_err(io(name))?;
        }
        Ok(volume)
    }

    fn folder(&self) -> PathBuf {
        self.root.join("o/a/w/b/v/v1")
    }

    /// The copy of the staged version `name` over `x`, expecting `x` to hold `expected`.
    fn copy(&self, name: &str, expected: &str) -> Result<String, StorageError> {
        let source = Prefix::key(&format!("o/a/w/b/v/v1/.staging/{name}"))?;
        let expected = hash_into(&mut expected.as_bytes(), std::io::sink()).map_err(io(name))?;
        let condition = TargetCondition::Etag(expected.etag());
        copy_blocking(&self.root, &source, None, &self.target, &condition, None)
    }

    fn x(&self) -> String {
        std::fs::read_to_string(self.folder().join("x")).unwrap_or_default()
    }

    /// Gives the kept files back their read permission.
    fn readable(&self) {
        use std::os::unix::fs::PermissionsExt as _;
        for e in std::fs::read_dir(self.folder())
            .into_iter()
            .flatten()
            .flatten()
        {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                let mode = std::fs::Permissions::from_mode(0o644);
                assert!(std::fs::set_permissions(e.path(), mode).is_ok());
            }
        }
    }

    /// What the kept names hold. No temporary name is left behind: the sweep would take it.
    fn kept(&self) -> Vec<String> {
        let names: Vec<_> = std::fs::read_dir(self.folder())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        assert!(!names.iter().any(|(n, _)| n.starts_with(TEMP_PREFIX)));
        let mut kept: Vec<String> = names
            .into_iter()
            .filter(|(n, _)| n.starts_with(KEPT_PREFIX))
            .filter_map(|(_, path)| std::fs::read_to_string(path).ok())
            .collect();
        kept.sort();
        kept
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A compute's write by rename: a new file takes the name.
fn outside_write(folder: &std::path::Path, bytes: &str) {
    let staged = folder.join("outside");
    let renamed =
        std::fs::write(&staged, bytes).and_then(|()| std::fs::rename(&staged, folder.join("x")));
    assert!(renamed.is_ok(), "{renamed:?}");
}

fn changed(got: &Result<String, StorageError>) -> bool {
    matches!(got, Err(StorageError::TargetChanged { .. }))
}

/// A second worker's late copy of a version already copied never takes the path, so the newer version a
/// first worker copies meanwhile cannot be taken off it and removed with the late copy's temporary file.
#[test]
fn a_late_second_copy_does_not_lose_the_newer_version() -> Result<(), StorageError> {
    let v = std::rc::Rc::new(Volume::new()?);
    v.copy("first", "last 14")?;
    let during = std::rc::Rc::clone(&v);
    let ran = std::rc::Rc::new(std::cell::Cell::new(false));
    let mark = std::rc::Rc::clone(&ran);
    set_hook(move |point| {
        if point == stop::Point::Exchanged {
            mark.set(true);
            let newer = during.copy("second", "first");
            assert!(newer.is_ok(), "{newer:?}");
        }
    });
    assert!(changed(&v.copy("first", "last 14")));
    if !ran.get() {
        v.copy("second", "first")?;
    }
    assert_eq!(v.x(), "last 15");
    assert_eq!(v.kept(), Vec::<String>::new());
    Ok(())
}

/// An outside write that lands while a copy is taking back an older outside write stays on the path, whether
/// it was renamed there or written into the copy's file, and the older one is kept, not removed.
#[test]
fn a_write_that_lands_before_the_way_back_stays() -> Result<(), StorageError> {
    for in_place in [false, true] {
        let v = Volume::new()?;
        let folder = v.folder();
        set_hook(move |point| match point {
            stop::Point::Checked => outside_write(&folder, "outside 1"),
            stop::Point::Exchanged if in_place => {
                assert!(std::fs::write(folder.join("x"), "outside two").is_ok());
            }
            stop::Point::Exchanged => outside_write(&folder, "outside two"),
            _ => {}
        });
        assert!(changed(&v.copy("first", "last 14")), "{in_place}");
        assert_eq!(v.x(), "outside two", "{in_place}");
        assert_eq!(v.kept(), ["outside 1"], "{in_place}");
    }
    Ok(())
}

/// A third write between the two exchanges of the way back: there is no third exchange, and it is kept.
#[test]
fn a_write_between_the_two_exchanges_back_is_kept() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    let exchanges = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = std::rc::Rc::clone(&exchanges);
    set_hook(move |point| match point {
        stop::Point::Checked => outside_write(&folder, "outside 1"),
        stop::Point::Exchanged => outside_write(&folder, "outside two"),
        stop::Point::Returned => {
            seen.set(seen.get() + 1);
            outside_write(&folder, "outside three");
        }
        _ => {}
    });
    assert!(changed(&v.copy("first", "last 14")));
    assert_eq!(exchanges.get(), 1);
    assert_eq!(v.x(), "outside three");
    assert_eq!(v.kept(), ["outside two"]);
    Ok(())
}

/// A write into the object that the way back put under the name, made there before the way back goes on, ends under
/// the name: it is newer than what came off.
#[test]
fn a_write_in_place_on_the_way_back_wins() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    set_hook(move |point| match point {
        stop::Point::Checked => outside_write(&folder, "outside 1"),
        stop::Point::Exchanged => outside_write(&folder, "outside two"),
        stop::Point::Returned => {
            assert!(std::fs::write(folder.join("x"), "outside three").is_ok());
        }
        _ => {}
    });
    assert!(changed(&v.copy("first", "last 14")));
    assert_eq!(v.x(), "outside three");
    assert_eq!(v.kept(), ["outside two"]);
    Ok(())
}

/// A write into the copy's file that leaves its length and modification time as they were is still seen.
#[test]
fn a_write_in_place_that_keeps_length_and_time_stays() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    set_hook(move |point| match point {
        stop::Point::Checked => outside_write(&folder, "outside 1"),
        stop::Point::Exchanged => {
            let path = folder.join("x");
            let written = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .and_then(|time| {
                    std::fs::write(&path, "FIRST")?;
                    std::fs::File::options()
                        .write(true)
                        .open(&path)?
                        .set_modified(time)
                });
            assert!(written.is_ok(), "{written:?}");
        }
        _ => {}
    });
    assert!(changed(&v.copy("first", "last 14")));
    assert_eq!(v.x(), "FIRST");
    assert_eq!(v.kept(), ["outside 1"]);
    Ok(())
}

/// Takes every permission off `path` and says whether this user can still read it (root can).
fn unreadable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::Permissions::from_mode(0o000);
    assert!(std::fs::set_permissions(path, mode).is_ok());
    std::fs::File::open(path).is_ok()
}

/// An outside write that cannot be read when it is to go back: a write over it in place is never taken for it,
/// nothing is exchanged twice, and the newer bytes are kept.
#[test]
fn a_write_over_an_unreadable_file_is_kept() -> Result<(), StorageError> {
    for in_place in [false, true] {
        let v = Volume::new()?;
        let folder = v.folder();
        let read_anyway = std::rc::Rc::new(std::cell::Cell::new(false));
        let mark = std::rc::Rc::clone(&read_anyway);
        set_hook(move |point| match point {
            stop::Point::Checked => outside_write(&folder, "outside 1"),
            stop::Point::Exchanged => {
                let x = folder.join("x");
                if in_place {
                    assert!(std::fs::write(&x, "newer 2").is_ok());
                }
                mark.set(unreadable(&x));
            }
            _ => {}
        });
        let got = v.copy("first", "last 14");
        if read_anyway.get() {
            // Root reads any file: the newer write is seen as one, and this user's own copy as its own.
            assert!(changed(&got), "{got:?}");
            let (x, kept): (&str, &[&str]) = if in_place {
                ("newer 2", &["outside 1"])
            } else {
                ("outside 1", &[])
            };
            assert_eq!((v.x().as_str(), v.kept()), (x, owned(kept)), "{in_place}");
        } else {
            assert!(matches!(got, Err(StorageError::Io { .. })), "{got:?}");
            assert_eq!(v.x(), "outside 1", "{in_place}");
            v.readable();
            let newer = if in_place { "newer 2" } else { "first" };
            assert_eq!(v.kept(), owned(&[newer]), "{in_place}");
        }
    }
    Ok(())
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|&n| n.to_owned()).collect()
}

/// A write into part of a file that is already read through is seen: the file is not taken for unchanged, and
/// nothing is unlinked. Both looks that lead to an unlink: the object that came out, and this call's own copy.
#[test]
fn a_write_while_a_file_is_read_is_seen() -> Result<(), StorageError> {
    for own_copy in [false, true] {
        let v = Volume::new()?;
        let folder = v.folder();
        let returned = std::rc::Rc::new(std::cell::Cell::new(false));
        let exchanged = std::rc::Rc::clone(&returned);
        let mut written = false;
        set_hook(move |point| match point {
            stop::Point::Checked if own_copy => outside_write(&folder, "outside 1"),
            stop::Point::Returned => exchanged.set(true),
            // The object that came out, or (after the exchange back) this call's copy.
            stop::Point::Hashed if !written && exchanged.get() == own_copy => {
                written = true;
                let kept = std::fs::read_dir(&folder).ok().and_then(|mut all| {
                    all.find_map(|e| {
                        let path = e.ok()?.path();
                        let name = path.file_name()?.to_string_lossy().into_owned();
                        name.starts_with(KEPT_PREFIX).then_some(path)
                    })
                });
                let done = kept.map(|path| std::fs::write(path, "LATE!"));
                assert!(matches!(done, Some(Ok(()))), "{done:?}");
            }
            _ => {}
        });
        assert!(changed(&v.copy("first", "last 14")), "{own_copy}");
        if own_copy {
            assert_eq!(v.x(), "LATE!");
            assert_eq!(v.kept(), ["outside 1"]);
        } else {
            assert_eq!(v.x(), "LATE!");
            assert_eq!(v.kept(), Vec::<String>::new());
        }
    }
    Ok(())
}

/// A kept file is not the sweep's, and `list` shows it once the copy that made it cannot still run.
#[tokio::test]
async fn a_kept_file_is_listed_and_outlives_the_sweep() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    let backend = FolderBackend::new(&v.root);
    let young = kept_name();
    let old = format!("{KEPT_PREFIX}1-1000-0");
    for name in [&young, &old] {
        std::fs::write(folder.join(name), "kept").map_err(io("kept"))?;
    }
    let later = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(24 * 30))
        .map_err(|_| io("later")(ErrorKind::InvalidInput.into()))?;
    backend.sweep_temp(None, later).await?;
    assert!(folder.join(&young).exists() && folder.join(&old).exists());
    let listed: Vec<String> = backend
        .list(&Prefix::folder("o/a/w/b/v/v1/")?)
        .await?
        .into_iter()
        .map(|e| e.key)
        .collect();
    assert!(
        listed.contains(&format!("o/a/w/b/v/v1/{old}")),
        "{listed:?}"
    );
    assert!(
        !listed.contains(&format!("o/a/w/b/v/v1/{young}")),
        "{listed:?}"
    );
    let key = Prefix::key(&format!("o/a/w/b/v/v1/{old}"))?;
    assert_eq!(backend.read(&key, 10).await?, b"kept");
    Ok(())
}

/// Changes the mode of the kept file: its ctime moves and its bytes do not.
fn chmod_kept(folder: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let done = std::fs::read_dir(folder).ok().and_then(|mut all| {
        all.find_map(|e| {
            let path = e.ok()?.path();
            let name = path.file_name()?.to_string_lossy().into_owned();
            let mode = std::fs::Permissions::from_mode(0o600);
            name.starts_with(KEPT_PREFIX)
                .then(|| std::fs::set_permissions(path, mode))
        })
    });
    assert!(matches!(done, Some(Ok(()))), "{done:?}");
}

/// A `chmod` while the old object is hashed changes no byte: the copy and the removal still happen.
#[test]
fn a_chmod_during_the_hash_stops_neither_a_copy_nor_a_removal() -> Result<(), StorageError> {
    let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
        .map_err(io("hash"))?
        .etag();
    for removal in [false, true] {
        let v = Volume::new()?;
        let folder = v.folder();
        let mut first = true;
        set_hook(move |point| {
            if point == stop::Point::Hashed && std::mem::take(&mut first) {
                chmod_kept(&folder);
            }
        });
        if removal {
            assert!(delete_match_blocking(&v.root, &v.target, &etag, None)?);
            assert_eq!(v.x(), "");
        } else {
            v.copy("first", "last 14")?;
            assert_eq!(v.x(), "first");
        }
        assert_eq!(v.kept(), Vec::<String>::new());
    }
    Ok(())
}

/// Another file renamed over the kept name right after it is opened, or while it is hashed: the unlink must not remove it.
#[test]
fn a_file_renamed_over_the_kept_name_during_the_hash_stays() -> Result<(), StorageError> {
    let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
        .map_err(io("hash"))?
        .etag();
    let cases = [stop::Point::Opened, stop::Point::Hashed]
        .into_iter()
        .flat_map(|at| [(at, false), (at, true)]);
    for (at, removal) in cases {
        let v = Volume::new()?;
        let folder = v.folder();
        let mut first = true;
        set_hook(move |point| {
            if point == at && std::mem::take(&mut first) {
                let done = std::fs::read_dir(&folder).ok().and_then(|mut all| {
                    all.find_map(|e| {
                        let path = e.ok()?.path();
                        let name = path.file_name()?.to_string_lossy().into_owned();
                        name.starts_with(KEPT_PREFIX).then(|| {
                            let other = folder.join("other");
                            std::fs::write(&other, "outside 1")?;
                            std::fs::rename(&other, &path)
                        })
                    })
                });
                assert!(matches!(done, Some(Ok(()))), "{done:?}");
            }
        });
        if removal {
            assert!(!delete_match_blocking(&v.root, &v.target, &etag, None)?);
        } else {
            assert!(changed(&v.copy("first", "last 14")));
        }
        assert_eq!(v.x(), "outside 1", "{at:?} {removal}");
        assert_eq!(v.kept(), Vec::<String>::new(), "{at:?} {removal}");
    }
    Ok(())
}

/// A user's file that only looks like a kept name, or names a time far ahead, is listed.
#[test]
fn only_a_young_name_of_the_stores_own_form_is_hidden() {
    assert!(hidden(&kept_name()));
    for name in [
        "report-9999999999999999999-1",
        "1-9999999999999999999999-1",
        "x-1-y",
    ] {
        assert!(!hidden(&format!("{KEPT_PREFIX}{name}")), "{name}");
    }
    let now = jiff::Timestamp::now().as_nanosecond();
    assert!(!hidden(&format!("{KEPT_PREFIX}report-{now}-1")));
}

/// A removal that finds another object once the name is away puts it back, or keeps it when the name is taken;
/// one that changes while it is read is not removed either.
#[test]
fn a_removal_keeps_what_it_does_not_name() -> Result<(), StorageError> {
    let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
        .map_err(io("hash"))?
        .etag();
    for taken in [false, true] {
        let v = Volume::new()?;
        let folder = v.folder();
        let mut first = true;
        set_hook(move |point| {
            if point == stop::Point::Aside && std::mem::take(&mut first) {
                let aside = std::fs::read_dir(&folder).ok().and_then(|mut all| {
                    all.find_map(|e| {
                        let path = e.ok()?.path();
                        let name = path.file_name()?.to_string_lossy().into_owned();
                        name.starts_with(KEPT_PREFIX).then_some(path)
                    })
                });
                let done = aside.map(|path| std::fs::write(path, "outside 1"));
                assert!(matches!(done, Some(Ok(()))), "{done:?}");
                if taken {
                    outside_write(&folder, "outside two");
                }
            }
        });
        assert!(!delete_match_blocking(&v.root, &v.target, &etag, None)?);
        if taken {
            assert_eq!(v.x(), "outside two");
            assert_eq!(v.kept(), ["outside 1"]);
        } else {
            assert_eq!(v.x(), "outside 1");
            assert_eq!(v.kept(), Vec::<String>::new());
        }
    }
    Ok(())
}

/// Whether this file system has `flock` on a folder (see `lock.rs`).
fn flocks(folder: &std::path::Path) -> bool {
    std::fs::File::open(folder)
        .is_ok_and(|f| rustix::fs::flock(&f, FlockOperation::NonBlockingLockExclusive).is_ok())
}

/// Once the caller's time has passed, nothing is written or removed: over an object, on a new key, and a
/// removal.
#[test]
fn nothing_is_written_past_the_deadline() -> Result<(), StorageError> {
    use crate::storage::Moment;

    let v = Volume::new()?;
    let over = TargetCondition::Etag(
        hash_into(&mut &b"last 14"[..], std::io::sink())
            .map_err(io("hash"))?
            .etag(),
    );
    let source = Prefix::key("o/a/w/b/v/v1/.staging/first")?;
    let new = Prefix::key("o/a/w/b/v/v1/y")?;
    let ended = CopyDeadline::new(Moment::now(), std::time::Duration::from_secs(60));
    ended.end();
    ended.renew(Moment::now(), std::time::Duration::from_secs(60));
    let passed = CopyDeadline::new(Moment::now(), std::time::Duration::ZERO);
    let expired = |e| matches!(e, Some(StorageError::Expired { .. }));
    for deadline in [&ended, &passed] {
        let got = copy_blocking(&v.root, &source, None, &v.target, &over, Some(deadline));
        assert!(expired(got.err()));
        let got = copy_blocking(
            &v.root,
            &source,
            None,
            &new,
            &TargetCondition::Absent,
            Some(deadline),
        );
        assert!(expired(got.err()));
        let etag = hash_into(&mut &b"last 14"[..], std::io::sink())
            .map_err(io("hash"))?
            .etag();
        let got = delete_match_blocking(&v.root, &v.target, &etag, Some(deadline));
        assert!(expired(got.err()));
    }
    assert_eq!(v.x(), "last 14");
    assert!(!v.folder().join("y").exists());
    assert!(v.kept().is_empty());
    Ok(())
}

/// With nothing newer, the outside write that came out of the exchange goes back and no file is left.
#[test]
fn an_outside_write_caught_by_the_exchange_goes_back() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    set_hook(move |point| {
        if point == stop::Point::Checked {
            outside_write(&folder, "outside 1");
        }
    });
    assert!(changed(&v.copy("first", "last 14")));
    assert_eq!(v.x(), "outside 1");
    assert_eq!(v.kept(), Vec::<String>::new());
    Ok(())
}

/// The folder is held from the check to the exchange, and a holder elsewhere (another process has its own
/// open descriptor, as here) makes a copy fail after its wait with the path untouched.
#[test]
fn one_writer_at_a_time_in_a_folder() -> Result<(), StorageError> {
    let v = Volume::new()?;
    let folder = v.folder();
    // Without `flock` on a folder only the lock in this process holds, which the tests above use.
    if !flocks(&folder) {
        return Ok(());
    }
    set_hook(move |point| {
        if point == stop::Point::Checked {
            let other = std::fs::File::open(&folder).map(OwnedFd::from);
            assert!(other.is_ok(), "{other:?}");
            if let Ok(other) = other {
                let held = rustix::fs::flock(&other, FlockOperation::NonBlockingLockExclusive);
                assert_eq!(held, Err(Errno::WOULDBLOCK));
                let held = lock::FolderLock::acquire(&other, Duration::ZERO).map(|_| ());
                assert_eq!(held.map_err(|e| e.kind()), Err(ErrorKind::WouldBlock));
            }
        }
    });
    v.copy("first", "last 14")?;
    let other = std::fs::File::open(v.folder()).map_err(io("folder"))?;
    rustix::fs::flock(&other, FlockOperation::LockExclusive).map_err(errno("folder"))?;
    // CI ends a test after the 60 seconds that a writer waits.
    lock::WAIT_HERE.set(Duration::from_millis(200));
    let got = v.copy("second", "first");
    assert!(
        matches!(&got, Err(StorageError::Io { source, .. }) if source.to_string().contains("held")),
        "{got:?}"
    );
    assert_eq!((v.x().as_str(), v.kept().len()), ("first", 0));
    drop(other);
    v.copy("second", "first")?;
    assert_eq!(v.x(), "last 15");
    Ok(())
}

/// A conditional delete removes the file it names, and leaves a different file where it was.
#[tokio::test]
async fn delete_match_removes_only_the_file_with_that_etag() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700); no security decision reads it.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-data-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let key = Prefix::key("o/a/w/b/c/c1/t/t1/data/part-1.parquet")?;
    store.put_new_data(&key, b"one".to_vec()).await?;
    let one = store.stat(&key).await?.map(|s| s.etag).unwrap_or_default();
    store.delete(&key).await?;
    store.put_new_data(&key, b"two".to_vec()).await?;
    assert!(!store.delete_match(&key, &one).await?);
    assert_eq!(store.read(&key, 16).await?, b"two");
    let two = store.stat(&key).await?.map(|s| s.etag).unwrap_or_default();
    assert!(store.delete_match(&key, &two).await?);
    assert!(store.stat(&key).await?.is_none());
    assert!(!store.delete_match(&key, &two).await?);
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

/// The sample install's data write: one create-only file under a catalog table's `data/`, nothing else, and
/// never through a symbolic link below the root.
#[tokio::test]
async fn put_new_data_writes_only_a_tables_data_file_once() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
    // decision reads it.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-data-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let key = Prefix::key("o/a/w/b/c/c1/t/t1/data/part-0.parquet")?;
    store.put_new_data(&key, b"PAR1".to_vec()).await?;
    assert_eq!(store.read(&key, 16).await?, b"PAR1");
    assert!(matches!(
        store.put_new_data(&key, b"x".to_vec()).await,
        Err(StorageError::AlreadyExists { .. })
    ));
    assert_eq!(store.read(&key, 16).await?, b"PAR1");
    for refused in [
        "o/a/w/b/c/c1/t/t1/metadata/v1.json",
        "o/a/w/b/c/c1/t/t1/data/x/y.parquet",
        "o/a/w/b/c/c1/t/t1/data/.tmp",
        "o/a/w/b/users/p/t/t1/data/a.parquet",
        "o/a/w/b/v/v1/.staging/h",
        "x/a/w/b/c/c1/t/t1/data/a.parquet",
    ] {
        let k = Prefix::key(refused)?;
        assert!(
            matches!(
                store.put_new_data(&k, Vec::new()).await,
                Err(StorageError::WrongShape { .. })
            ),
            "{refused}"
        );
    }
    let folder = Prefix::folder("o/a/w/b/c/c1/t/t1/data/")?;
    assert!(store.put_new_data(&folder, Vec::new()).await.is_err());
    let outside = dir.join("outside");
    std::fs::create_dir_all(&outside).map_err(io("outside"))?;
    std::os::unix::fs::symlink(&outside, dir.join("o/a/w/link")).map_err(io("link"))?;
    let through = Prefix::key("o/a/w/link/c/c1/t/t1/data/a.parquet")?;
    assert!(store.put_new_data(&through, b"x".to_vec()).await.is_err());
    assert!(
        std::fs::read_dir(&outside)
            .map_err(io("outside"))?
            .next()
            .is_none()
    );
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

#[tokio::test]
async fn put_log_chunk_writes_only_a_task_logs_chunk_once() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name); no security
    // decision reads it.
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-log-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let key = Prefix::key("o/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000")?;
    store.put_log_chunk(&key, b"{}\n".to_vec()).await?;
    assert!(matches!(
        store.put_log_chunk(&key, b"x".to_vec()).await,
        Err(StorageError::AlreadyExists { .. })
    ));
    assert_eq!(store.read(&key, 16).await?, b"{}\n");
    for refused in [
        "o/a/w/b/v/v1/jobs/r1/load/0000000000000000",
        "o/a/w/b/v/v1/jobs/r1/load/0-1/x/0000000000000000",
        "o/a/w/b/v/v1/files/r1/load/0-1/0000000000000000",
        "o/a/w/b/c/c1/jobs/r1/load/0-1/0000000000000000",
        "x/a/w/b/v/v1/jobs/r1/load/0-1/0000000000000000",
    ] {
        let k = Prefix::key(refused)?;
        assert!(
            matches!(
                store.put_log_chunk(&k, Vec::new()).await,
                Err(StorageError::WrongShape { .. })
            ),
            "{refused}"
        );
    }
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

/// A share's pages are written once, read back whole, and removed with their folder; no other share is touched.
#[tokio::test]
async fn a_share_is_written_once_read_and_removed() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name).
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-share-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let request = |share: &str, mode| -> Result<KeyRequest, StorageError> {
        Ok(KeyRequest {
            org_id: "a".to_owned(),
            workspace_id: "b".to_owned(),
            principal_id: "p".to_owned(),
            object_id: share.to_owned(),
            prefix: Prefix::folder(&format!("o/a/w/b/v/v1/shares/{share}"))?,
            mode,
            caller: Caller::ResultShare,
            member_id: None,
            support_id: "s".to_owned(),
        })
    };
    let page = |share: &str| Prefix::key(&format!("o/a/w/b/v/v1/shares/{share}/page-0.json"));
    for share in ["s1", "s2"] {
        let write = request(share, AccessMode::ShareWrite)?;
        store
            .put_new(&write, &page(share)?, b"[1]".to_vec())
            .await?;
        assert!(matches!(
            store.put_new(&write, &page(share)?, b"[2]".to_vec()).await,
            Err(StorageError::AlreadyExists { .. })
        ));
    }
    let read = request("s1", AccessMode::ShareRead)?;
    assert_eq!(store.read_share(&read, &page("s1")?, 9).await?, b"[1]");
    assert!(matches!(
        store.read_share(&read, &page("s2")?, 9).await,
        Err(StorageError::OutsideKey { .. })
    ));
    let shares = Prefix::folder("o/a/w/b/v/v1/shares")?;
    assert!(matches!(
        store.remove_share(&shares).await,
        Err(StorageError::WrongShape { .. })
    ));
    for _ in 0..2 {
        store.remove_share(&read.prefix).await?;
    }
    assert!(!dir.join("o/a/w/b/v/v1/shares/s1").exists());
    assert!(dir.join("o/a/w/b/v/v1/shares/s2/page-0.json").exists());
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

/// The removal of a run's logs takes that run's folder whole, follows no link, and takes no other folder.
#[tokio::test]
async fn remove_run_logs_takes_one_runs_folder_only() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name).
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-unlog-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let jobs = "o/a/w/b/v/v1/jobs";
    for chunk in [
        "r1/load/0-1/0",
        "r1/load/0-2/0",
        "r1/send/0-1/0",
        "r2/load/0-1/0",
    ] {
        let key = Prefix::key(&format!("{jobs}/{chunk}"))?;
        store.put_log_chunk(&key, b"{}\n".to_vec()).await?;
    }
    let run = dir.join(jobs).join("r1");
    std::fs::write(run.join(format!("load/{TEMP_PREFIX}x")), b"half").map_err(io("temp"))?;
    std::os::unix::fs::symlink(dir.join(jobs).join("r2"), run.join("link")).map_err(io("link"))?;

    for refused in [
        "o/a/w/b/v/v1/jobs/",
        "o/a/w/b/v/v1/",
        "o/a/w/b/v/v1/files/r1/",
        "o/a/w/b/c/c1/jobs/r1/",
        "o/a/w/b/v/v1/jobs/r1/load/",
    ] {
        assert!(
            matches!(
                store.remove_run_logs(&Prefix::folder(refused)?).await,
                Err(StorageError::WrongShape { .. })
            ),
            "{refused}"
        );
    }
    assert!(matches!(
        store
            .remove_run_logs(&Prefix::key("o/a/w/b/v/v1/jobs/r1")?)
            .await,
        Err(StorageError::WrongShape { .. })
    ));
    assert!(run.join("load/0-1/0").exists());

    let folder = Prefix::folder("o/a/w/b/v/v1/jobs/r1/")?;
    store.remove_run_logs(&folder).await?;
    assert!(!run.exists());
    assert!(dir.join(jobs).join("r2/load/0-1/0").exists());
    store.remove_run_logs(&folder).await?;
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

/// The staging write of product-analytics events: one create-only file in the staging folder, nothing else.
#[tokio::test]
async fn put_staged_events_writes_only_a_staging_file_once() -> Result<(), StorageError> {
    // A test-only scratch folder, created exclusively (0700, failing on an existing name).
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let dir = std::env::temp_dir().join(format!("krishiv-staged-{}", temp_name()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(io("root"))?;
    let store = FolderBackend::new(dir.clone());
    let key = Prefix::key("system/product_events/_staging/a.ndjson")?;
    store.put_staged_events(&key, b"{}\n".to_vec()).await?;
    assert_eq!(store.read(&key, 16).await?, b"{}\n");
    assert!(matches!(
        store.put_staged_events(&key, b"x".to_vec()).await,
        Err(StorageError::AlreadyExists { .. })
    ));
    for refused in [
        "system/product_events/a.ndjson",
        "system/product_events/_staging/d/a.ndjson",
        "system/product_events/_staging/.tmp",
        "o/a/system/product_events/_staging/a.ndjson",
        "o/a/w/b/c/c1/t/t1/data/a.parquet",
    ] {
        let k = Prefix::key(refused)?;
        assert!(
            matches!(
                store.put_staged_events(&k, Vec::new()).await,
                Err(StorageError::WrongShape { .. })
            ),
            "{refused}"
        );
    }
    std::fs::remove_dir_all(&dir).map_err(io("root"))?;
    Ok(())
}

#[test]
fn temp_names_differ_and_carry_the_prefix() {
    let (a, b) = (temp_name(), temp_name());
    assert_ne!(a, b);
    assert!(a.starts_with(TEMP_PREFIX));
}
