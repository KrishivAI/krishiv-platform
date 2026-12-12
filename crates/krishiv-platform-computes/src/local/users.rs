// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `compute.local_users`: the operating-system user range a `local` member runs as.
//!
//! The range is read from a root-owned file, [`COMPUTE_USERS_FILE`], never from `platformd`'s own settings, so a
//! stolen `platformd` cannot widen it or point it at another user. The file holds one line, the range's first and
//! last user name (`krishiv-cmp-0 krishiv-cmp-31`); blank lines and lines starting with `#` are skipped. The
//! names are looked up in `/etc/passwd` only: a user only a name service knows is refused, because its uid could
//! change under a running member. The range is every uid from the first user's to the last user's, and each of
//! them must have an `/etc/passwd` entry *(reading mine: a uid with no user is never handed out)*.
//!
//! [`UserRange::check`] refuses uid 0, `platformd`'s own uid and an overlap with `sandbox.local_users`;
//! [`check_root_owned`] refuses the file when it or any directory above it is not owned by root or is group- or
//! other-writable, or is a symbolic link. [`UserRange::pick`] is the allocation rule: a user no row holds (a
//! held-back user counts as held), a freed user going first to a waiting member of the compute whose member
//! last held it, then to the other waiting members oldest first, and the lowest user no waiting member is given
//! to a member that does not wait.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::ops::RangeInclusive;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// The root-owned file that names the range.
pub const COMPUTE_USERS_FILE: &str = "/etc/krishiv/compute-users";

/// The root-owned file that names `sandbox.local_users`, which must not overlap.
pub const SANDBOX_USERS_FILE: &str = "/etc/krishiv/sandbox-users";

/// The users file the names are looked up in.
pub const PASSWD_FILE: &str = "/etc/passwd";

/// Why a range is refused. `platformd` and `krishiv doctor` refuse to start on any of them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    /// The file (or one of its directories) could not be read or is not root's alone.
    #[error("{path}: {reason}")]
    File {
        /// The path refused.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The file does not hold exactly one line of two user names.
    #[error("{COMPUTE_USERS_FILE}: expected one line `<first user> <last user>`")]
    Format,
    /// A name of the file has no `/etc/passwd` entry.
    #[error("user {0} is not in /etc/passwd (a user only a name service knows is refused)")]
    UnknownUser(String),
    /// The first user's uid is above the last user's.
    #[error("the first user's uid {first} is above the last user's {last}")]
    Reversed {
        /// The first user's uid.
        first: u32,
        /// The last user's uid.
        last: u32,
    },
    /// A uid inside the range has no `/etc/passwd` entry.
    #[error("uid {0} of the range has no /etc/passwd entry")]
    Hole(u32),
    /// The range holds uid 0.
    #[error("the range holds uid 0 (root)")]
    Root,
    /// The range holds `platformd`'s own uid.
    #[error("the range holds platformd's own uid {0}")]
    Own(u32),
    /// The range shares uids with `sandbox.local_users`.
    #[error("the range overlaps sandbox.local_users")]
    Overlap,
    /// The range's last uid is above `i32::MAX`: `compute_members.local_uid` is a Postgres `integer`, and
    /// 4294967295 is `(uid_t)-1`, which `setresuid` reads as "leave unchanged".
    #[error("the range's last uid {0} is above {max}", max = i32::MAX)]
    TooHigh(u32),
}

/// A checked `compute.local_users` range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRange {
    first: String,
    last: String,
    uids: RangeInclusive<u32>,
}

impl UserRange {
    /// Resolves the file's text against `/etc/passwd`'s text.
    ///
    /// # Errors
    /// [`RangeError::Format`], [`RangeError::UnknownUser`], [`RangeError::Reversed`] or [`RangeError::Hole`].
    pub fn resolve(file: &str, passwd: &str) -> Result<Self, RangeError> {
        let (first, last) = parse_names(file)?;
        let users = passwd_users(passwd);
        let uid = |name: &str| {
            users
                .get(name)
                .copied()
                .ok_or_else(|| RangeError::UnknownUser(name.to_owned()))
        };
        let (lo, hi) = (uid(&first)?, uid(&last)?);
        if lo > hi {
            return Err(RangeError::Reversed {
                first: lo,
                last: hi,
            });
        }
        let known: BTreeSet<u32> = users.values().copied().collect();
        if let Some(hole) = (lo..=hi).find(|u| !known.contains(u)) {
            return Err(RangeError::Hole(hole));
        }
        Ok(Self {
            first,
            last,
            uids: lo..=hi,
        })
    }

    /// Reads and resolves the range from [`COMPUTE_USERS_FILE`] and [`PASSWD_FILE`], after
    /// [`check_root_owned`], then [`check`](Self::check)s it.
    ///
    /// # Errors
    /// Any [`RangeError`].
    pub fn load(own_uid: u32, sandbox: Option<&Self>) -> Result<Self, RangeError> {
        let path = Path::new(COMPUTE_USERS_FILE);
        check_root_owned(path)?;
        let read = |p: &str| {
            fs::read_to_string(p).map_err(|e| RangeError::File {
                path: p.to_owned(),
                reason: e.to_string(),
            })
        };
        let range = Self::resolve(&read(COMPUTE_USERS_FILE)?, &read(PASSWD_FILE)?)?;
        range.check(own_uid, sandbox)?;
        Ok(range)
    }

    /// Refuses a uid above `i32::MAX`, uid 0, `platformd`'s own uid and an overlap with `sandbox.local_users`.
    ///
    /// # Errors
    /// [`RangeError::TooHigh`], [`RangeError::Root`], [`RangeError::Own`] or [`RangeError::Overlap`].
    pub fn check(&self, own_uid: u32, sandbox: Option<&Self>) -> Result<(), RangeError> {
        if i32::try_from(*self.uids.end()).is_err() {
            return Err(RangeError::TooHigh(*self.uids.end()));
        }
        if self.uids.contains(&0) {
            return Err(RangeError::Root);
        }
        if self.uids.contains(&own_uid) {
            return Err(RangeError::Own(own_uid));
        }
        if let Some(s) = sandbox
            && self.uids.start() <= s.uids.end()
            && s.uids.start() <= self.uids.end()
        {
            return Err(RangeError::Overlap);
        }
        Ok(())
    }

    /// Whether `uid` is one of the range.
    #[must_use]
    pub fn contains(&self, uid: u32) -> bool {
        self.uids.contains(&uid)
    }

    /// The range's uids.
    #[must_use]
    pub fn uids(&self) -> RangeInclusive<u32> {
        self.uids.clone()
    }

    /// The names the file gave, first and last, for messages (`krishiv doctor`, the refusal's text).
    #[must_use]
    pub fn names(&self) -> (&str, &str) {
        (&self.first, &self.last)
    }

    /// The user `asking` is given, or `None` ("who gets a freed user"). `held` are the users a row holds (held
    /// back included); `last_holder` names, for a user once held and freed, the compute whose member held it
    /// last; `waiters` are the members waiting for a user (`pending`, `local_user_freeing`, none given yet),
    /// oldest first.
    ///
    /// The free users are matched to the waiters, lowest uid first: a user whose last holder's compute has a waiter
    /// goes to that compute's oldest one, then every user left goes to the oldest waiter left. `asking` takes its
    /// match; a member with none (it does not wait, or every free user went to an older waiter) takes the lowest
    /// free user no waiter was matched to. A waiting member therefore never loses a freed user to a member that
    /// asked after it, and a compute that freed a user while its next member waits gets that user back.
    #[must_use]
    pub fn pick<M: PartialEq, C: PartialEq>(
        &self,
        held: &BTreeSet<u32>,
        last_holder: &BTreeMap<u32, C>,
        waiters: &[Waiter<M, C>],
        asking: &M,
    ) -> Option<u32> {
        let free: Vec<u32> = self.uids.clone().filter(|u| !held.contains(u)).collect();
        // `matched[i]`: the free user of `free[i]`'s waiter, by index into `waiters`.
        let mut matched: Vec<Option<usize>> = vec![None; free.len()];
        let mut served = vec![false; waiters.len()];
        for (i, uid) in free.iter().enumerate() {
            let Some(compute) = last_holder.get(uid) else {
                continue;
            };
            if let Some(w) =
                (0..waiters.len()).find(|&w| !served[w] && waiters[w].compute == *compute)
            {
                matched[i] = Some(w);
                served[w] = true;
            }
        }
        for slot in &mut matched {
            if slot.is_none()
                && let Some(w) = (0..waiters.len()).find(|&w| !served[w])
            {
                *slot = Some(w);
                served[w] = true;
            }
        }
        let own = free
            .iter()
            .zip(&matched)
            .find(|(_, w)| w.is_some_and(|w| waiters[w].member == *asking));
        if let Some((uid, _)) = own {
            return Some(*uid);
        }
        free.iter()
            .zip(&matched)
            .find(|(_, w)| w.is_none())
            .map(|(uid, _)| *uid)
    }
}

/// A member waiting for a user of the range, for [`UserRange::pick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiter<M, C> {
    /// The member.
    pub member: M,
    /// Its compute.
    pub compute: C,
}

/// The file's one line, as two names.
fn parse_names(text: &str) -> Result<(String, String), RangeError> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let line = lines.next().ok_or(RangeError::Format)?;
    if lines.next().is_some() {
        return Err(RangeError::Format);
    }
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(a), Some(b), None) => Ok((a.to_owned(), b.to_owned())),
        _ => Err(RangeError::Format),
    }
}

/// Name to uid of `/etc/passwd`'s text; lines that do not parse are skipped (they name no user): a record is the
/// seven `passwd(5)` fields with a non-empty name and a numeric uid and gid, so an incomplete line inside the range
/// is a [`RangeError::Hole`], never a user to hand out. A name listed
/// twice keeps its first line's uid, as `getpwnam` does; its second line's uid then has no user here, so inside
/// the range it is a [`RangeError::Hole`] on purpose: a uid whose name resolves elsewhere is never handed out.
fn passwd_users(text: &str) -> HashMap<String, u32> {
    let mut users = HashMap::new();
    for (name, uid) in text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let [name, _password, uid, gid, _gecos, _home, _shell] = f.as_slice() else {
                return None;
            };
            let uid: u32 = uid.parse().ok()?;
            gid.parse::<u32>().ok()?;
            (!name.is_empty()).then(|| ((*name).to_owned(), uid))
        })
    {
        users.entry(name).or_insert(uid);
    }
    users
}

/// Refuses `path` unless it is a regular file and it and every directory above it are owned by root, not group-
/// or other-writable and not symbolic links.
///
/// # Errors
/// [`RangeError::File`] naming the first path refused.
pub fn check_root_owned(path: &Path) -> Result<(), RangeError> {
    check_owned_with(path, |p| {
        fs::symlink_metadata(p).map(|m| Facts {
            symlink: m.file_type().is_symlink(),
            file: m.file_type().is_file(),
            uid: m.uid(),
            mode: m.mode(),
        })
    })
}

/// What [`check_root_owned`] reads of one path (`lstat`, so a link is seen as a link).
#[derive(Debug, Clone, Copy)]
struct Facts {
    symlink: bool,
    file: bool,
    uid: u32,
    mode: u32,
}

/// [`check_root_owned`] over a metadata lookup, so a test can refuse a parent of a valid leaf.
fn check_owned_with(
    path: &Path,
    lstat: impl Fn(&Path) -> std::io::Result<Facts>,
) -> Result<(), RangeError> {
    // A relative path's working directory and its parents are not walked, and an empty one names no file: only an
    // absolute path is checked whole.
    if !path.is_absolute() {
        return Err(RangeError::File {
            path: path.display().to_string(),
            reason: "not an absolute path".to_owned(),
        });
    }
    for p in path.ancestors() {
        let refuse = |reason: String| RangeError::File {
            path: p.display().to_string(),
            reason,
        };
        let m = lstat(p).map_err(|e| refuse(e.to_string()))?;
        if m.symlink {
            return Err(refuse("a symbolic link".to_owned()));
        }
        if p == path && !m.file {
            return Err(refuse("not a regular file".to_owned()));
        }
        if m.uid != 0 {
            return Err(refuse(format!("owned by uid {}, not root", m.uid)));
        }
        if m.mode & 0o022 != 0 {
            return Err(refuse(format!(
                "group- or other-writable (mode {:o})",
                m.mode & 0o7777
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        krishiv:x:1000:1000::/home/krishiv:/bin/bash\n\
        krishiv-cmp-0:x:2000:2000::/nonexistent:/usr/sbin/nologin\n\
        krishiv-cmp-1:x:2001:2001::/nonexistent:/usr/sbin/nologin\n\
        krishiv-cmp-2:x:2002:2002::/nonexistent:/usr/sbin/nologin\n\
        krishiv-sbx-0:x:2002:2002::/nonexistent:/usr/sbin/nologin\n\
        krishiv-sbx-1:x:2003:2003::/nonexistent:/usr/sbin/nologin\n\
        gap:x:2005:2005::/nonexistent:/usr/sbin/nologin\n";

    /// The refusal, or (so the next assertion fails and shows it) the accepted value as a `File` reason.
    fn refused<T: std::fmt::Debug>(r: Result<T, RangeError>) -> RangeError {
        match r {
            Err(e) => e,
            Ok(v) => RangeError::File {
                path: "accepted".to_owned(),
                reason: format!("{v:?}"),
            },
        }
    }

    fn raw(uids: RangeInclusive<u32>) -> UserRange {
        UserRange {
            first: "a".to_owned(),
            last: "b".to_owned(),
            uids,
        }
    }

    #[test]
    fn resolves_one_line_with_comments() -> TestResult {
        let r = UserRange::resolve("# compute users\n\nkrishiv-cmp-0 krishiv-cmp-2\n", PASSWD)?;
        assert_eq!(r.uids(), 2000..=2002);
        assert_eq!(r.names(), ("krishiv-cmp-0", "krishiv-cmp-2"));
        assert!(r.contains(2001) && !r.contains(2003));
        Ok(())
    }

    #[test]
    fn refuses_bad_files() {
        for text in ["", "# only\n", "a\n", "a b c\n", "a b\nc d\n"] {
            assert_eq!(
                refused(UserRange::resolve(text, PASSWD)),
                RangeError::Format,
                "{text:?}"
            );
        }
        assert_eq!(
            refused(UserRange::resolve("krishiv-cmp-0 nobody-here", PASSWD)),
            RangeError::UnknownUser("nobody-here".to_owned())
        );
        assert_eq!(
            refused(UserRange::resolve("krishiv-cmp-2 krishiv-cmp-0", PASSWD)),
            RangeError::Reversed {
                first: 2002,
                last: 2000
            }
        );
        assert_eq!(
            refused(UserRange::resolve("krishiv-cmp-0 gap", PASSWD)),
            RangeError::Hole(2004)
        );
    }

    #[test]
    fn checks_root_own_and_sandbox_overlap() -> TestResult {
        assert_eq!(refused(raw(0..=5).check(1000, None)), RangeError::Root);
        assert_eq!(
            refused(raw(999..=1001).check(1000, None)),
            RangeError::Own(1000)
        );
        let sbx = UserRange::resolve("krishiv-sbx-0 krishiv-sbx-1", PASSWD)?;
        let wide = UserRange::resolve("krishiv-cmp-0 krishiv-cmp-2", PASSWD)?;
        assert_eq!(refused(wide.check(1000, Some(&sbx))), RangeError::Overlap);
        let narrow = UserRange::resolve("krishiv-cmp-0 krishiv-cmp-1", PASSWD)?;
        assert_eq!(narrow.check(1000, Some(&sbx)), Ok(()));
        Ok(())
    }

    #[test]
    fn refuses_a_uid_above_i32_max() {
        let top = u32::try_from(i32::MAX).unwrap_or(u32::MAX);
        assert_eq!(raw(top - 1..=top).check(1000, None), Ok(()));
        assert_eq!(
            refused(raw(top - 1..=top + 1).check(1000, None)),
            RangeError::TooHigh(top + 1)
        );
        // The old `nfsnobody`, and `(uid_t)-1` itself.
        assert_eq!(
            refused(raw(4_294_967_290..=u32::MAX).check(1000, None)),
            RangeError::TooHigh(u32::MAX)
        );
    }

    #[test]
    fn a_name_listed_twice_keeps_its_first_uid() {
        let users = passwd_users("dup:x:2000:2000::/:/bin/false\ndup:x:3000:3000::/:/bin/false\n");
        assert_eq!(users.get("dup"), Some(&2000));
    }

    #[test]
    fn an_incomplete_record_inside_the_range_is_a_hole_not_a_user() {
        for interior in [
            "missing:x:2001",
            "missing:x:2001:2001",
            "missing:x:2001:staff::/:/bin/false",
            "missing:x:2001:2001::/:/bin/false:extra",
        ] {
            let passwd = format!(
                "first:x:2000:2000::/:/bin/false\n{interior}\nlast:x:2002:2002::/:/bin/false\n"
            );
            assert_eq!(
                refused(UserRange::resolve("first last", &passwd)),
                RangeError::Hole(2001),
                "{interior:?}"
            );
        }
        let complete = "first:x:2000:2000::/:/bin/false\nmid:x:2001:2001::/:/bin/false\n\
            last:x:2002:2002::/:/bin/false\n";
        assert_eq!(
            UserRange::resolve("first last", complete).map(|r| r.uids()),
            Ok(2000..=2002)
        );
    }

    fn waiter(member: u8, compute: char) -> Waiter<u8, char> {
        Waiter { member, compute }
    }

    #[test]
    fn with_no_waiter_the_lowest_free_user_is_taken() -> TestResult {
        let r = UserRange::resolve("krishiv-cmp-0 krishiv-cmp-2", PASSWD)?;
        let none = BTreeMap::<u32, char>::new();
        assert_eq!(r.pick(&BTreeSet::new(), &none, &[], &1), Some(2000));
        assert_eq!(
            r.pick(&BTreeSet::from([2000, 2002]), &none, &[], &1),
            Some(2001)
        );
        assert_eq!(
            r.pick(&BTreeSet::from([2000, 2001, 2002]), &none, &[], &1),
            None
        );
        Ok(())
    }

    #[test]
    fn a_freed_user_goes_back_to_its_computes_waiter_first() {
        let r = raw(10..=12);
        // 10 was last held by compute 'b', 11 by 'a'; 12 is held.
        let last = BTreeMap::from([(10, 'b'), (11, 'a')]);
        let held = BTreeSet::from([12]);
        // Waiter 1 ('a') is older than waiter 2 ('b'): each still gets its own compute's user.
        let waiters = [waiter(1, 'a'), waiter(2, 'b')];
        assert_eq!(r.pick(&held, &last, &waiters, &1), Some(11));
        assert_eq!(r.pick(&held, &last, &waiters, &2), Some(10));
        // A member that does not wait gets nothing while every free user is matched to a waiter.
        assert_eq!(r.pick(&held, &last, &waiters, &3), None);
    }

    #[test]
    fn users_no_compute_claims_go_to_the_oldest_waiters_left() {
        let r = raw(10..=13);
        // 11 goes back to 'a's waiter 2; 10 and 12 then go to waiters 1 and 3 (oldest first); 13 is left.
        let last = BTreeMap::from([(10, 'z'), (11, 'a')]);
        let waiters = [waiter(1, 'b'), waiter(2, 'a'), waiter(3, 'c')];
        let held = BTreeSet::new();
        assert_eq!(r.pick(&held, &last, &waiters, &1), Some(10));
        assert_eq!(r.pick(&held, &last, &waiters, &2), Some(11));
        assert_eq!(r.pick(&held, &last, &waiters, &3), Some(12));
        assert_eq!(r.pick(&held, &last, &waiters, &4), Some(13));
    }

    #[test]
    fn a_waiter_left_without_a_user_gets_none_and_two_waiters_of_one_compute_go_oldest_first() {
        let r = raw(10..=11);
        let last = BTreeMap::from([(11, 'a')]);
        let held = BTreeSet::from([10]);
        let waiters = [waiter(1, 'a'), waiter(2, 'a')];
        assert_eq!(r.pick(&held, &last, &waiters, &1), Some(11));
        assert_eq!(r.pick(&held, &last, &waiters, &2), None);
    }

    #[test]
    fn root_owned_check() {
        // Fixed metadata, so the host's `/etc` (a link on some runners) does not decide the answer.
        let fixed = |p: &Path| {
            Ok(Facts {
                symlink: false,
                file: p == Path::new("/etc/passwd"),
                uid: 0,
                mode: if p == Path::new("/etc/passwd") {
                    0o100_644
                } else {
                    0o040_755
                },
            })
        };
        assert_eq!(check_owned_with(Path::new("/etc/passwd"), fixed), Ok(()));
        // A root-owned directory is not the file.
        assert!(matches!(
            check_owned_with(Path::new("/etc"), fixed),
            Err(RangeError::File { reason, .. }) if reason == "not a regular file"
        ));
        // A relative or empty path is refused before any lookup: its parents cannot be walked.
        for p in ["passwd", "etc/passwd", ""] {
            assert!(matches!(
                check_owned_with(Path::new(p), fixed),
                Err(RangeError::File { reason, .. }) if reason == "not an absolute path"
            ));
        }
        // A path that is never created, only checked to be missing; nothing is written there.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let missing = std::env::temp_dir().join("krishiv-no-such-file");
        assert!(matches!(
            check_root_owned(&missing),
            Err(RangeError::File { .. })
        ));
        // A valid root-owned file under each kind of refused parent: the refusal names the parent, not the leaf.
        let leaf = Facts {
            symlink: false,
            file: true,
            uid: 0,
            mode: 0o100_644,
        };
        let dir = Facts {
            symlink: false,
            file: false,
            uid: 0,
            mode: 0o040_755,
        };
        for (parent, reason) in [
            (
                Facts {
                    mode: 0o041_777,
                    ..dir
                },
                "group- or other-writable (mode 1777)",
            ),
            (
                Facts {
                    mode: 0o040_775,
                    ..dir
                },
                "group- or other-writable (mode 775)",
            ),
            (Facts { uid: 1000, ..dir }, "owned by uid 1000, not root"),
            (
                Facts {
                    symlink: true,
                    ..dir
                },
                "a symbolic link",
            ),
        ] {
            let got = check_owned_with(Path::new("/etc/krishiv/compute-users"), |p| {
                Ok(match p.to_str() {
                    Some("/etc/krishiv/compute-users") => leaf,
                    Some("/etc/krishiv") => parent,
                    _ => dir,
                })
            });
            assert_eq!(
                got,
                Err(RangeError::File {
                    path: "/etc/krishiv".to_owned(),
                    reason: reason.to_owned()
                })
            );
        }
        // The same tree with an allowed parent passes, and the root's refusal names the root.
        let lookup = |root: Facts| {
            move |p: &Path| {
                Ok(match p.to_str() {
                    Some("/etc/krishiv/compute-users") => leaf,
                    Some("/") => root,
                    _ => dir,
                })
            }
        };
        assert_eq!(
            check_owned_with(Path::new("/etc/krishiv/compute-users"), lookup(dir)),
            Ok(())
        );
        assert!(matches!(
            check_owned_with(
                Path::new("/etc/krishiv/compute-users"),
                lookup(Facts { uid: 7, ..dir })
            ),
            Err(RangeError::File { path, .. }) if path == "/"
        ));
    }
}
