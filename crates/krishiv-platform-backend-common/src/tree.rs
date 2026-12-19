// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Removal of a tree that customer code may have made unremovable: [`remove_tree`] for `platformd`'s delete of a
//! member or sandbox that ran as `platformd`'s user (on `local`, and the directory a `docker` member may write),
//! [`empty`] for the `clean` helper, which runs as the member's user. Both walk a tree of any depth with a bounded
//! number of descriptors: customer code may make a tree deeper than the descriptor limit, and a tree that cannot be
//! removed would hold its user back for good.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::Path;

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

/// `O_PATH`: opened without read or search permission, and a symlink is never followed.
fn path_flags() -> OFlags {
    OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// Removes everything inside `dir` and keeps `dir` itself: the `clean` helper's step, as the member's user, in
/// the member's directory (`platformd`'s, with the member's named entry, so the helper cannot change its mode).
///
/// # Errors
/// `dir` is not a directory (a symlink is refused), or an entry could not be removed.
pub fn empty(dir: &Path) -> io::Result<()> {
    let top = rustix::fs::open(dir, path_flags(), Mode::empty())?;
    empty_at(top)
}

/// Removes the directory `dir` and everything in it; one already gone is not an error. `dir` and every directory
/// below it are given back the owner's `rwx` first, so a tree customer code made unremovable (`mkdir x; touch
/// x/f; chmod 500 x`, or `chmod 000 x`: the code ran as `platformd`'s user) goes too.
///
/// # Errors
/// `dir` is not a directory (a symlink is refused), or an entry could not be removed.
pub fn remove_tree(dir: &Path) -> io::Result<()> {
    let top = match rustix::fs::open(dir, path_flags(), Mode::empty()) {
        Ok(top) => top,
        Err(Errno::NOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    give_back(&top)?;
    empty_at(top)?;
    match rustix::fs::unlinkat(rustix::fs::CWD, dir, AtFlags::REMOVEDIR) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The owner's `rwx` on the directory at `fd`, set through `/proc/self/fd/<n>`: that inode, never a path that
/// could be swapped.
fn give_back(fd: &OwnedFd) -> io::Result<()> {
    rustix::fs::chmod(format!("/proc/self/fd/{}", fd.as_raw_fd()), Mode::RWXU)?;
    Ok(())
}

/// Empties the directory at `top` depth first, holding no names (P3 and nit 2): each level's listing stays open
/// while its entries are removed, and is closed only to go down. An entry is first removed as an empty directory
/// (`unlinkat(REMOVEDIR)`), then as a file or symlink (`ENOTDIR`); the walk goes down only into a directory that
/// is not empty (`ENOTEMPTY`), with `openat` (`O_PATH | O_NOFOLLOW`, so a symlink is unlinked, never followed),
/// giving it its owner's `rwx` before listing it. Back up through `..`, whose device and inode must be the ones
/// it went down from (it runs after the processes that used it are ended, so nothing should move the tree; if
/// something does the walk stops with an error instead of removing elsewhere), the parent is listed again from
/// its start, where the emptied directory now goes at its `rmdir`. A level is listed again until a listing finds
/// nothing (customer code chooses how many entries a directory has). Held at once: the current directory, its
/// listing, and for a moment its child or parent; in memory, one device and inode per level.
fn empty_at(top: OwnedFd) -> io::Result<()> {
    let mut ids = vec![id_of(&top)?];
    let mut at = top;
    loop {
        match pass(&at)? {
            Pass::Descend(name) => {
                match rustix::fs::openat(&at, name.as_c_str(), path_flags(), Mode::empty()) {
                    Ok(sub) => {
                        give_back(&sub)?;
                        ids.push(id_of(&sub)?);
                        at = sub;
                    }
                    // Gone, or no longer a directory: the next listing of this level sees what is there.
                    Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Pass::Removed => {}
            Pass::Empty => {
                // This level is empty: go back up; the parent's next listing removes it (the top stays).
                ids.pop();
                let Some(&parent_id) = ids.last() else {
                    return Ok(());
                };
                let parent = rustix::fs::openat(&at, "..", path_flags(), Mode::empty())?;
                if id_of(&parent)? != parent_id {
                    return Err(io::Error::other(
                        "the tree moved while it was removed: `..` is not the directory the walk came from",
                    ));
                }
                at = parent;
            }
        }
    }
}

/// What one listing of a level did.
enum Pass {
    /// It found nothing: the level is empty.
    Empty,
    /// It removed what it found; the level is listed again, as a removal during a listing may hide an entry.
    Removed,
    /// It found a directory that is not empty, named here, to go down into (its listing is closed).
    Descend(CString),
}

/// One listing of the directory at `at`, kept open while its entries are removed.
fn pass(at: &OwnedFd) -> io::Result<Pass> {
    let listing = rustix::fs::openat(
        at,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut found = false;
    for entry in rustix::fs::Dir::new(listing)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        found = true;
        match rustix::fs::unlinkat(at, name, AtFlags::REMOVEDIR) {
            Ok(()) | Err(Errno::NOENT) => {}
            // Not a directory, or a symlink: unlinked.
            Err(Errno::NOTDIR) => match rustix::fs::unlinkat(at, name, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(e) => return Err(e.into()),
            },
            Err(Errno::NOTEMPTY | Errno::EXIST) => return Ok(Pass::Descend(name.to_owned())),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(if found { Pass::Removed } else { Pass::Empty })
}

fn id_of(fd: &OwnedFd) -> io::Result<(u64, u64)> {
    let st = rustix::fs::fstat(fd)?;
    Ok((st.st_dev, st.st_ino))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn empty_removes_what_is_inside_keeps_the_directory_and_follows_no_link() -> io::Result<()> {
        let base = scratch("empty")?;
        let dir = base.join("member");
        let outside = base.join("outside");
        fs::create_dir_all(dir.join("locked/deeper"))?;
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("keep"), "x")?;
        fs::write(dir.join("file"), "x")?;
        fs::write(dir.join("locked/deeper/f"), "x")?;
        std::os::unix::fs::symlink(&outside, dir.join("link"))?;
        fs::set_permissions(dir.join("locked/deeper"), fs::Permissions::from_mode(0o0))?;
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o500))?;
        // The top path is checked while the link still exists: a link is refused, and so is a regular file.
        let link_refused = empty(&dir.join("link")).is_err();
        let file_refused = empty(&outside.join("keep")).is_err();
        let link_kept = fs::symlink_metadata(dir.join("link")).map(|m| m.file_type().is_symlink());
        let emptied = empty(&dir);
        let left = fs::read_dir(&dir).map(Iterator::count);
        let kept = outside.join("keep").exists();
        let _ = fs::remove_dir_all(&base);
        assert!(link_refused, "a symbolic link as the top path is refused");
        assert!(file_refused, "a regular file as the top path is refused");
        assert!(link_kept?, "the refused link is left as it was");
        emptied?;
        assert_eq!(left?, 0);
        assert!(kept, "the link's target is untouched by the descent");
        Ok(())
    }

    /// A scratch directory of its own per test, made with `mkdir` mode 0700, which fails when the name exists:
    /// nobody else can have placed or opened it.
    fn scratch(tag: &str) -> io::Result<std::path::PathBuf> {
        use std::os::unix::fs::DirBuilderExt as _;
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!("krishiv-tree-{tag}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir)
    }

    /// A tree 1,100 levels deep (a 2,200-byte path, as one `os.makedirs` makes it), deeper than the descriptor
    /// limit this test sets, with a file at the bottom and a `chmod 000` directory at level 300 (below the old
    /// walk's 256-level cut-off).
    fn deep_tree(dir: &Path) -> io::Result<()> {
        let deep: std::path::PathBuf = (0..1_100).map(|_| "a").collect();
        fs::create_dir_all(dir.join(&deep))?;
        fs::write(dir.join(&deep).join("f"), "x")?;
        let locked: std::path::PathBuf = (0..300).map(|_| "a").collect();
        fs::set_permissions(dir.join(locked), fs::Permissions::from_mode(0o0))?;
        Ok(())
    }

    /// Runs `body` in a child process of this test binary (`--exact`), so a process-wide change such as a lower
    /// descriptor limit never reaches a sibling test that `cargo test` runs on another thread; in that child,
    /// runs `body`. The child must report one test passed, so a name that matches none fails.
    fn in_child(test: &str, body: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        const CHILD: &str = "KRISHIV_TEST_CHILD";
        let name = test
            .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap_or(test);
        if std::env::var_os(CHILD).is_some_and(|v| v == name) {
            return body();
        }
        // The test binary runs itself again to set a process-wide limit in a child; no path from input.
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let out = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", name, "--nocapture", "--test-threads", "1"])
            .env(CHILD, name)
            .output()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || !stdout.contains(" 1 passed;") {
            return Err(io::Error::other(format!(
                "{name} in a child process: {}\n{stdout}{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    /// Sets the soft descriptor limit to `n` for the rest of the process (run it [`in_child`]) and answers the
    /// old one; a limit that does not take is an error, never a test run under the old limit.
    fn limit_descriptors(n: u64) -> io::Result<rustix::process::Rlimit> {
        use rustix::process::{Resource, getrlimit, setrlimit};
        let old = getrlimit(Resource::Nofile);
        setrlimit(
            Resource::Nofile,
            rustix::process::Rlimit {
                current: Some(n),
                maximum: old.maximum,
            },
        )?;
        let now = getrlimit(Resource::Nofile).current;
        if now != Some(n) {
            return Err(io::Error::other(format!(
                "the descriptor limit is {now:?} after setting {n}"
            )));
        }
        Ok(old)
    }

    /// Puts back the limit [`limit_descriptors`] answered and checks that it took.
    fn restore_descriptors(old: rustix::process::Rlimit) -> io::Result<()> {
        use rustix::process::{Resource, getrlimit, setrlimit};
        setrlimit(Resource::Nofile, old)?;
        let now = getrlimit(Resource::Nofile);
        if (now.current, now.maximum) != (old.current, old.maximum) {
            return Err(io::Error::other("the descriptor limit was not restored"));
        }
        Ok(())
    }

    #[test]
    fn empty_and_remove_tree_take_a_tree_deeper_than_the_descriptor_limit() -> io::Result<()> {
        in_child(
            concat!(
                module_path!(),
                "::empty_and_remove_tree_take_a_tree_deeper_than_the_descriptor_limit"
            ),
            deeper_than_the_descriptor_limit,
        )
    }

    fn deeper_than_the_descriptor_limit() -> io::Result<()> {
        let base = scratch("deep")?;
        let member = base.join("member");
        let gone = base.join("gone");
        deep_tree(&member)?;
        deep_tree(&gone)?;
        let old = limit_descriptors(64)?;
        let emptied = empty(&member);
        let removed = remove_tree(&gone);
        restore_descriptors(old)?;
        let left = fs::read_dir(&member).map(Iterator::count);
        let gone_exists = gone.exists();
        let _ = remove_tree(&base);
        emptied?;
        removed?;
        assert_eq!(left?, 0);
        assert!(!gone_exists);
        Ok(())
    }

    /// A tree `width` wide at each of `depth` levels: `width` files and `width` directories per level, the next
    /// level under the last directory.
    fn wide_tree(dir: &Path, width: usize, depth: usize) -> io::Result<usize> {
        let mut at = dir.to_path_buf();
        let mut made = 0;
        for _ in 0..depth {
            fs::create_dir_all(&at)?;
            for i in 0..width {
                fs::write(at.join(format!("f{i}")), "x")?;
                fs::create_dir(at.join(format!("d{i}")))?;
                made += 2;
            }
            at = at.join(format!("d{}", width - 1));
        }
        Ok(made)
    }

    /// Fable review c4a89cab0, finding 1, and 9a01ce4fc P3: a level wider than any one buffer of the listing,
    /// and levels each with many entries, all go with no names held, and empty directories are removed without
    /// being opened.
    #[test]
    fn wide_levels_and_empty_directories_are_removed_with_no_names_held() -> io::Result<()> {
        let base = scratch("wide")?;
        let deep = base.join("deep");
        let wide = base.join("wide");
        wide_tree(&deep, 7, 6)?;
        wide_tree(&wide, 5_000, 1)?;
        // An empty directory nobody may open is removed by its `rmdir`, never by a descent.
        fs::set_permissions(wide.join("d0"), fs::Permissions::from_mode(0o0))?;
        let by_deep = empty(&deep);
        let by_wide = empty(&wide);
        let left_deep = fs::read_dir(&deep).map(Iterator::count);
        let left_wide = fs::read_dir(&wide).map(Iterator::count);
        let _ = remove_tree(&base);
        by_deep?;
        by_wide?;
        assert_eq!(left_deep?, 0);
        assert_eq!(left_wide?, 0);
        Ok(())
    }

    #[test]
    fn remove_tree_takes_a_locked_top_and_a_tree_already_gone() -> io::Result<()> {
        let base = scratch("top")?;
        let dir = base.join("member");
        fs::create_dir_all(dir.join("x"))?;
        fs::write(dir.join("x/f"), "x")?;
        fs::set_permissions(dir.join("x"), fs::Permissions::from_mode(0o500))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o0))?;
        let removed = remove_tree(&dir);
        let again = remove_tree(&dir);
        let exists = dir.exists();
        let _ = fs::remove_dir_all(&base);
        removed?;
        again?;
        assert!(!exists);
        Ok(())
    }
}
