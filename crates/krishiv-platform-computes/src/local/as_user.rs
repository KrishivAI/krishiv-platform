// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend's part of `compute.local_users`: a member that runs as its own user has two directories
//! outside `platformd`'s data directory, and every signal to it goes through the `krishiv-launch` helper
//! ([`super::launch`]), as the member's user (`platformd` has no `CAP_KILL`).
//!
//! - **The member's directory** `<members>/<member>` ([`LocalUsers::members`]): made by `create`, mode `0700`
//!   with the access list of [`acl`](super::acl) (the member's user named `rwx`); the member's working directory
//!   and `HOME`. It holds two files `platformd` puts there: the member's private key `key.pem` and its
//!   resource-group file, `0600`, written as the member's user by the `key` and `groups` helpers
//!   ([`super::own_file`]), since the engine refuses a key others may read and a group file of another user's, and
//!   `platformd` has no `CAP_CHOWN`. `platformd` opens no path in it by name: the `clean` helper empties it as
//!   the member's user, then `platformd` removes it with `rmdir`; only for a member that never ran does
//!   `platformd` unlink those two and their temporary names by name, through a no-follow descriptor of the directory.
//! - **The identity directory** `<members>/<member>.identity`: `platformd`'s, the member's user named `r-x`, its
//!   files `0644`, so the member reads them and can plant nothing there.
//! - `<data dir>/computes/<member>/` keeps `member.json`, `state.json` and `logs/` (the log writer's ring, which
//!   the member reaches only through its pipe; or, with no writer configured, its two log files, handed down as
//!   descriptors), which the member never reaches by name.
//!
//! **Order at the end** (`delete`): the member's processes ended, its cgroup removed (without a cgroup, every
//! process of its user ended, so no stray holds the log pipe), the log writer drained, `clean` with the directory,
//! `rmdir` of the directory, the identity directory removed, then the data directory: so the store's
//! `local_uid_freed_at`, set in the transaction that forgets the object, comes after every entry naming the user
//! is gone.

use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::events::{self, Segment};
use super::launch::{Call, CleanCall, ReadCall, SegmentRead, Sig, SignalCall, WriteCall};
use super::own_file::OwnFile;
use super::{
    LocalBackend, LocalUsers, MemberId, ReadyProbe, StateFile, acl, invalid, ref_member,
    unavailable,
};
use crate::backend::{BackendError, BackendRef};

/// The mode of the members' root when `platformd` makes it: others may pass through to their own directory.
const MEMBERS_ROOT_MODE: u32 = 0o711;

impl<P: ReadyProbe> LocalBackend<P> {
    /// The configuration of `compute.local_users` for a member that runs as `run_as`: `None` for a member that
    /// runs as `platformd`'s user.
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when the member has a user but no helper is configured.
    pub(super) fn users(
        &self,
        run_as: Option<u32>,
    ) -> Result<Option<(u32, &LocalUsers)>, BackendError> {
        match (run_as, &self.config.local_users) {
            (None, _) => Ok(None),
            (Some(uid), Some(users)) => Ok(Some((uid, users))),
            (Some(uid), None) => Err(invalid(format!(
                "the member runs as user {uid} of compute.local_users, but no launch helper is configured"
            ))),
        }
    }

    /// The user `create` recorded in the member's data directory before the user's directories (`None` when it
    /// recorded none).
    ///
    /// # Errors
    /// The file does not read or does not hold a uid.
    pub(super) fn user_marker(&self, m: MemberId) -> Result<Option<u32>, BackendError> {
        match fs::read_to_string(self.dir(m).join(super::USER_MARKER)) {
            Ok(text) => text
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| invalid(format!("member {m}: its user file holds no uid"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unavailable("member's user file", &e)),
        }
    }

    /// The user `uid` of the member's marker, for a member whose `member.json` does not read: kept only when the
    /// member's directory's access list (which only `platformd` can change) still names `uid`, or when the
    /// directory is gone (nothing of the user's is left there to clean).
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when the directory names another user or none; `Unavailable` when it does not
    /// read.
    pub(super) fn recorded_user(&self, m: MemberId, uid: u32) -> Result<u32, BackendError> {
        let Some((_, users)) = self.users(Some(uid))? else {
            return Ok(uid);
        };
        let dir = Self::member_dir(users, m);
        let fd = match open_dir(&dir) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(uid),
            Err(e) => return Err(unavailable("member directory", &e)),
        };
        match acl::is(&fd, uid, acl::RWX) {
            Ok(true) => Ok(uid),
            Ok(false) => Err(invalid(format!(
                "member {m}: its user file names uid {uid}, but its directory's access list does not; \
                 not cleaned as that user"
            ))),
            Err(e) => Err(unavailable(
                &format!("access list of {}", dir.display()),
                &e,
            )),
        }
    }

    /// The member's directory under [`LocalUsers::members`].
    pub(super) fn member_dir(users: &LocalUsers, m: MemberId) -> PathBuf {
        users.members.join(m.0.to_string())
    }

    /// The directory of the member's trust files: `<members>/<member>.identity` for a member with a user,
    /// `<data dir>/computes/<member>/identity` otherwise.
    pub(super) fn identity_dir(&self, m: MemberId, run_as: Option<u32>) -> PathBuf {
        match (run_as, &self.config.local_users) {
            (Some(_), Some(users)) => users.members.join(format!("{}.identity", m.0)),
            _ => self.dir(m).join("identity"),
        }
    }

    /// `create`'s part: the member's directory and its identity directory, each with its access list.
    pub(super) fn make_user_dirs(
        &self,
        m: MemberId,
        uid: u32,
        users: &LocalUsers,
    ) -> Result<(), BackendError> {
        members_root(&users.members)?;
        for (dir, named) in [
            (Self::member_dir(users, m), acl::RWX),
            (self.identity_dir(m, Some(uid)), acl::RX),
        ] {
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                // A `create` retried: the member has not run yet, so the directory holds nothing of its own.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(unavailable("member directory", &e)),
            }
            let fd = open_dir(&dir).map_err(|e| unavailable("member directory", &e))?;
            acl::set(&fd, uid, named)
                .map_err(|e| unavailable(&format!("access list of {}", dir.display()), &e))?;
        }
        Ok(())
    }

    /// `delete`'s part, before the data directory goes: `clean` empties the member's directory as its user,
    /// then the directory is removed (`rmdir`) and the identity directory with it
    /// ([`remove_user_dirs_unrun`](Self::remove_user_dirs_unrun)).
    ///
    /// # Errors
    /// [`BackendError::Invalid`] when the member has a user but no helper is configured: its strays and its
    /// directory cannot be ended or removed, so the object stays and its user is held back.
    pub(super) async fn remove_user_dirs(
        &self,
        m: MemberId,
        run_as: Option<u32>,
    ) -> Result<(), BackendError> {
        if let Some((uid, users)) = self.users(run_as)? {
            let dir = Self::member_dir(users, m);
            let exists = match fs::symlink_metadata(&dir) {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(unavailable("member directory", &e)),
            };
            if exists {
                self.helper(Call::Clean(CleanCall {
                    uid,
                    dir: Some(dir),
                }))
                .await?;
            } else {
                self.helper_idle(uid).await?;
            }
        }
        self.remove_user_dirs_unrun(m)
    }

    /// The member's directory removed (`rmdir`) and its identity directory with it, with no `clean`: for a
    /// member whose directory was emptied, or whose `run_as` is unknown (a half object, which never ran, so its
    /// directory can hold only the files `create` had the helper write, which are unlinked by name through the
    /// directory's descriptor (an `unlink` never follows a link; `platformd` owns the directory); `rmdir` refuses
    /// anything else). Nothing without `compute.local_users`.
    pub(super) fn remove_user_dirs_unrun(&self, m: MemberId) -> Result<(), BackendError> {
        let Some(users) = &self.config.local_users else {
            return Ok(());
        };
        let dir = Self::member_dir(users, m);
        match open_dir(&dir) {
            Ok(fd) => {
                for name in OwnFile::ALL.iter().flat_map(|f| [f.name(), f.temp()]) {
                    match rustix::fs::unlinkat(&fd, name, rustix::fs::AtFlags::empty()) {
                        Ok(()) | Err(rustix::io::Errno::NOENT) => {}
                        Err(e) => {
                            return Err(unavailable(
                                &format!("unlink {}", dir.join(name).display()),
                                &e.into(),
                            ));
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(unavailable(&format!("open {}", dir.display()), &e)),
        }
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(unavailable(&format!("rmdir {}", dir.display()), &e)),
        }
        let identity = users.members.join(format!("{}.identity", m.0));
        match fs::remove_dir_all(&identity) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(unavailable("identity directory", &e)),
        }
    }

    /// Writes `file` into the member's directory, `0600`, the member's own, through the helper
    /// (`local/own_file.rs`): the engine refuses a key group or others may read and a group file that is another
    /// user's, and the identity directory's files are `platformd`'s, `0644`. The content goes on the helper's
    /// stdin, never in an argument.
    pub(super) async fn write_own(
        &self,
        m: MemberId,
        uid: u32,
        users: &LocalUsers,
        file: OwnFile,
        content: &[u8],
    ) -> Result<(), BackendError> {
        let call = Call::Write(WriteCall {
            file,
            uid,
            dir: Self::member_dir(users, m),
        });
        self.helper_io(call, Some(content.to_vec()))
            .await
            .map(|_| ())
    }

    /// The path the engine reads its key from: `<member dir>/key.pem` for a member with a user
    /// ([`Self::write_own`]), else `key_in_identity` (the identity directory's own `key.pem`, `0600`).
    pub(super) fn key_path(
        &self,
        m: MemberId,
        run_as: Option<u32>,
        key_in_identity: &Path,
    ) -> PathBuf {
        match (run_as, &self.config.local_users) {
            (Some(_), Some(users)) => Self::member_dir(users, m).join(OwnFile::Key.name()),
            _ => key_in_identity.to_path_buf(),
        }
    }

    /// The member's resource-group file: in its own directory for a member with a user, else in its data
    /// directory. The engine writes a replacement beside it and renames, so the directory is one it may write.
    pub(super) fn groups_path(&self, m: MemberId, run_as: Option<u32>) -> PathBuf {
        match (run_as, &self.config.local_users) {
            (Some(_), Some(users)) => Self::member_dir(users, m),
            _ => self.dir(m),
        }
        .join(OwnFile::Groups.name())
    }

    /// `create`'s part: the member's resource-group file, the engine's own (`0600`).
    pub(super) async fn write_groups(
        &self,
        m: MemberId,
        run_as: Option<u32>,
        document: &str,
    ) -> Result<(), BackendError> {
        if let Some((uid, users)) = self.users(run_as)? {
            return self
                .write_own(m, uid, users, OwnFile::Groups, document.as_bytes())
                .await;
        }
        super::write_replace(&self.groups_path(m, None), document.as_bytes(), 0o600)
            .map_err(|e| unavailable(OwnFile::Groups.name(), &e))
    }

    /// Ends every process of the member's user, through the helper (the hard stop without a cgroup).
    pub(super) async fn end_user(&self, uid: u32) -> Result<(), BackendError> {
        self.helper(Call::Clean(CleanCall { uid, dir: None })).await
    }

    /// Signals the process recorded in `s` (or its group), as the member's user, only while it still has its
    /// recorded start time. A zombie leader is signalled too, so its group can be ended before it is reaped. The
    /// helper is waited for on a blocking thread.
    pub(super) async fn signal_as(
        &self,
        uid: u32,
        s: &StateFile,
        sig: Sig,
        group: bool,
    ) -> Result<(), BackendError> {
        self.helper(signal_call(uid, s, sig, group)).await
    }

    /// [`Self::signal_as`] waiting on this thread: for the synchronous startup sweep only.
    pub(super) fn signal_as_blocking(
        &self,
        uid: u32,
        s: &StateFile,
        sig: Sig,
        group: bool,
    ) -> Result<(), BackendError> {
        self.helper_blocking(&signal_call(uid, s, sig, group))
    }

    /// The event directory of a member that runs as its own user, `<member dir>/events` (`local/events.rs`):
    /// `None` for a member that runs as `platformd`'s user (no event file is set for it here; one its spec names
    /// is `platformd`'s own and opened directly).
    ///
    /// # Errors
    /// The reference is not this backend's, or the member's file does not read.
    pub async fn event_dir(&self, r: &BackendRef) -> Result<Option<(u32, PathBuf)>, BackendError> {
        let m = ref_member(r)?;
        // Under the member's lock and through `resolve`'s install and reference checks, as every call that takes
        // a reference (Fable 11fded480 nit); the lock is not held across the read itself, which the helper bounds.
        let held = self.lock(m).await?;
        let Some(file) = self.resolve(r)? else {
            return Err(invalid(format!("member {m}: no object")));
        };
        drop(held);
        Ok(self
            .users(file.run_as)?
            .map(|(uid, users)| (uid, Self::member_dir(users, m).join(events::DIR))))
    }

    /// The segments of the event file of a member with a user, listed by the `read` helper as the member's user
    /// (`local/events.rs`); `None` for a member without one ([`Self::event_dir`]).
    ///
    /// # Errors
    /// As [`Self::event_dir`]; the helper refused (the directory is a link) or failed.
    pub async fn event_segments(
        &self,
        r: &BackendRef,
    ) -> Result<Option<Vec<Segment>>, BackendError> {
        let Some((uid, dir)) = self.event_dir(r).await? else {
            return Ok(None);
        };
        let out = self
            .helper_output(Call::Read(ReadCall {
                uid,
                dir,
                segment: None,
            }))
            .await?;
        events::parse_list(&String::from_utf8_lossy(&out))
            .map(Some)
            .map_err(|reason| BackendError::Unavailable { reason })
    }

    /// At most `max` bytes ([`events::READ_MAX`] at most) of segment `number` of the event file of a member with
    /// a user, from `from`, read by the `read` helper as the member's user: a link, a FIFO or anything but a
    /// regular file is refused, so nothing of `platformd`'s is read.
    ///
    /// # Errors
    /// [`BackendError::Invalid`] for a member without a user or a `max` over the bound; as
    /// [`Self::event_segments`].
    pub async fn read_events(
        &self,
        r: &BackendRef,
        number: u64,
        from: u64,
        max: u64,
    ) -> Result<Vec<u8>, BackendError> {
        if max > events::READ_MAX {
            return Err(invalid(format!(
                "an event read of {max} bytes is over {}",
                events::READ_MAX
            )));
        }
        let Some((uid, dir)) = self.event_dir(r).await? else {
            return Err(invalid(
                "the member runs as platformd's user: its event file is not read through the helper",
            ));
        };
        self.helper_output(Call::Read(ReadCall {
            uid,
            dir,
            segment: Some(SegmentRead { number, from, max }),
        }))
        .await
    }

    /// Runs the helper and waits for it on a blocking thread: `clean` walks `/proc` and empties a directory, which
    /// can take a while for a large spill tree, so no runtime worker waits for it. The user's helper lock is taken
    /// first and moved into the blocking task, so it is held until the helper exits even when this call is dropped
    /// or times out; the whole wait (for an earlier helper of the user, then for this one) is bounded by
    /// [`LocalUsers::helper_bound`] (and no retry may succeed while an earlier `clean` of the same user can still
    /// run).
    async fn helper(&self, call: Call) -> Result<(), BackendError> {
        self.helper_output(call).await.map(|_| ())
    }

    /// [`Self::helper`], answering what the helper wrote on stdout (`read`'s listing or bytes; bounded by the
    /// call: [`events::LISTED`] lines or `max` bytes).
    ///
    /// A `read` holds the user's helper lock like the other calls, so a `signal` or `clean` of the same member
    /// waits for it within its own bound and can answer "did not finish" once while that helper runs to its end
    /// in the blocking task. The lock is fair and every helper is ended at its bound, so no member can hold it;
    /// a collector that calls `read` every pass (CM-E3) must leave room for this (Fable 0d526a8dc, nit 4).
    async fn helper_output(&self, call: Call) -> Result<Vec<u8>, BackendError> {
        self.helper_io(call, None).await
    }

    /// [`Self::helper_output`], with `input` written to the helper's stdin (`key`'s key; `None`: stdin is
    /// `/dev/null`).
    async fn helper_io(&self, call: Call, input: Option<Vec<u8>>) -> Result<Vec<u8>, BackendError> {
        let Some(users) = &self.config.local_users else {
            return Err(invalid("no launch helper is configured"));
        };
        let uid = call.uid();
        let launch = users.launch.clone();
        let bound = users.helper_bound;
        let lock = self.helper_lock(uid)?;
        let run = async move {
            let held = lock.lock_owned().await;
            tokio::task::spawn_blocking(move || {
                let out = run_helper_within(&launch, &call, Some(bound), input);
                drop(held);
                out
            })
            .await
            .map_err(|e| unavailable("launch helper", &io::Error::other(e)))?
        };
        tokio::time::timeout(users.helper_bound, run)
            .await
            .unwrap_or_else(|_| Err(helper_timed_out(uid, users.helper_bound)))
    }

    /// Waits, within [`LocalUsers::helper_bound`], until no helper of `uid` runs: for a `delete` that needs no
    /// helper of its own, so it never reports success while an earlier call's `clean` can still run.
    pub(super) async fn helper_idle(&self, uid: u32) -> Result<(), BackendError> {
        let Some(users) = &self.config.local_users else {
            return Ok(());
        };
        let lock = self.helper_lock(uid)?;
        tokio::time::timeout(users.helper_bound, lock.lock_owned())
            .await
            .map(drop)
            .map_err(|_| helper_timed_out(uid, users.helper_bound))
    }

    /// The helper lock of `uid` ([`LocalBackend::helpers`]).
    fn helper_lock(
        &self,
        uid: u32,
    ) -> Result<std::sync::Arc<tokio::sync::Mutex<()>>, BackendError> {
        let mut helpers = self.helpers.lock().map_err(|_| BackendError::Unavailable {
            reason: "the helper lock table is poisoned".into(),
        })?;
        Ok(std::sync::Arc::clone(helpers.entry(uid).or_default()))
    }

    /// Runs the helper and waits for it on this thread: the synchronous startup sweep's signal.
    fn helper_blocking(&self, call: &Call) -> Result<(), BackendError> {
        let Some(users) = &self.config.local_users else {
            return Err(invalid("no launch helper is configured"));
        };
        run_helper(&users.launch, call).map(|_| ())
    }
}

/// Makes the members' root when it is missing, with [`MEMBERS_ROOT_MODE`] set explicitly (a `mkdir` mode is cut
/// by the umask: under `077` it would be `0700`, and no member's user could pass through to its directory); an
/// existing root is checked, never changed: it must be a directory others may pass through, owned by
/// `platformd`'s user and writable by no one else, since `recorded_user` trusts that only `platformd` changes a
/// member directory's access list.
fn members_root(root: &Path) -> Result<(), BackendError> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent).map_err(|e| unavailable("members' directory", &e))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {
            return fs::set_permissions(root, fs::Permissions::from_mode(MEMBERS_ROOT_MODE))
                .map_err(|e| unavailable("members' directory", &e));
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(unavailable("members' directory", &e)),
    }
    let meta = fs::metadata(root).map_err(|e| unavailable("members' directory", &e))?;
    if !meta.is_dir() {
        return Err(invalid(format!(
            "the members' directory {} is not a directory",
            root.display()
        )));
    }
    let mode = meta.permissions().mode() & 0o7777;
    let euid = rustix::process::geteuid().as_raw();
    if meta.uid() != euid || mode & 0o022 != 0 {
        return Err(invalid(format!(
            "the members' directory {} is owned by uid {} with mode {mode:o}: it must be owned by platformd's \
             user (uid {euid}) and writable by no one else, as {MEMBERS_ROOT_MODE:o}",
            root.display(),
            meta.uid(),
        )));
    }
    if mode & 0o001 == 0 {
        return Err(invalid(format!(
            "the members' directory {} has mode {mode:o}: others cannot pass through it, so no member's user \
             reaches its own directory (it needs o+x, as {MEMBERS_ROOT_MODE:o})",
            root.display()
        )));
    }
    Ok(())
}

/// The helper's `signal` call for the process recorded in `s`.
fn signal_call(uid: u32, s: &StateFile, signal: Sig, group: bool) -> Call {
    Call::Signal(SignalCall {
        uid,
        pid: s.pid,
        ticks: s.start_ticks,
        signal,
        group,
    })
}

/// The error of a helper call that ran out of [`LocalUsers::helper_bound`].
fn helper_timed_out(uid: u32, bound: std::time::Duration) -> BackendError {
    BackendError::Unavailable {
        reason: format!(
            "the launch helper for user {uid} did not finish within {bound:?}; it is ended (`SIGKILL`) at its own \
             bound, and the user's next helper call waits for that"
        ),
    }
}

/// Runs `launch` for `call` and waits for it; answers its stdout (empty but for `read`). Its stderr line is the
/// error.
fn run_helper(launch: &Path, call: &Call) -> Result<Vec<u8>, BackendError> {
    run_helper_within(launch, call, None, None)
}

/// How often [`run_helper_within`] looks whether a bounded helper ended.
const HELPER_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// [`run_helper`], and with `bound` set the helper is ended (`SIGKILL`) once it runs that long, so a stuck
/// `signal`, `clean` or `read` frees the user's helper lock instead of failing every later call of the user. The helper
/// keeps `platformd`'s real uid for these calls, so `platformd` may signal it, and it is `platformd`'s unreaped
/// child, so its pid names it until the wait below (Fable 4a9ef2808 nit); `clean` is safe to end midway.
fn run_helper_within(
    launch: &Path,
    call: &Call,
    bound: Option<std::time::Duration>,
    input: Option<Vec<u8>>,
) -> Result<Vec<u8>, BackendError> {
    let mut child = call
        .command(launch)
        .env_clear()
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| unavailable(&format!("spawn {}", launch.display()), &e))?;
    // Written on a thread of its own and closed after, so a helper that does not read cannot block this wait,
    // which still ends it at the bound; a helper that exits early only breaks the pipe of that thread.
    let feed = child.stdin.take().zip(input).map(|(mut stdin, bytes)| {
        std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = stdin.write_all(&bytes);
        })
    });
    // `read` answers up to [`events::READ_MAX`] bytes, more than a pipe holds: both pipes are drained while the
    // helper runs, so it never blocks on a full pipe and is ended at the bound for that.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    if let Some(bound) = bound {
        let started = std::time::Instant::now();
        loop {
            match child.try_wait() {
                Ok(None) => {}
                Ok(Some(_)) => break,
                Err(e) => {
                    // Not left unreaped: end and reap it before giving up (Fable 6fa2609c0 nit).
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(unavailable("wait for the launch helper", &e));
                }
            }
            if started.elapsed() >= bound {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(HELPER_POLL);
        }
    }
    let status = child
        .wait()
        .map_err(|e| unavailable("wait for the launch helper", &e))?;
    if let Some(feed) = feed {
        // The helper has exited, so its end of the pipe is closed and the writer has returned.
        let _ = feed.join();
    }
    let out = std::process::Output {
        status,
        stdout: joined(stdout)?,
        stderr: joined(stderr)?,
    };
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(BackendError::Unavailable {
        reason: format!(
            "{} ({}): {}",
            launch.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    })
}

/// Reads `pipe` to its end on a thread of its own (an absent pipe reads empty).
fn drain<R: io::Read + Send + 'static>(
    pipe: Option<R>,
) -> std::thread::JoinHandle<io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    })
}

/// What a [`drain`] thread read. The helper has exited, and `signal`, `clean` and `read` start no process, so
/// nothing else holds its pipes and the read has ended.
fn joined(reader: std::thread::JoinHandle<io::Result<Vec<u8>>>) -> Result<Vec<u8>, BackendError> {
    reader
        .join()
        .map_err(|_| BackendError::Unavailable {
            reason: "the launch helper's pipe reader panicked".into(),
        })?
        .map_err(|e| unavailable("read the launch helper's output", &e))
}

/// Opens a directory for its access list, never through a symlink.
fn open_dir(dir: &Path) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    Ok(rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}
