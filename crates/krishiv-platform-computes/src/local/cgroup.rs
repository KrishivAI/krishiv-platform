// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The delegated cgroup of the `local` backend: one cgroup v2 directory per member, `<cgroup
//! root>/i-<install>/m-<member>/`, under a subtree delegated to `platformd` (systemd `Delegate=yes`). The install
//! level keeps two installs given the same subtree apart: each sweeps and kills only below its own `i-<install>`
//! (CS15).
//!
//! **Into the cgroup before the engine runs.** `pre_exec` is unsafe (forbidden here) and `clone3`'s
//! `CLONE_INTO_CGROUP` is not in std, so the member is spawned through a two-line `/bin/sh` trampoline
//! ([`Cgroups::command`]): the shell writes its own pid into the member's `cgroup.procs`, then `exec`s the engine,
//! which keeps the pid and the process start time. No engine code runs outside the cgroup; a write that fails ends
//! the shell with [`MOVE_FAILED`] before the `exec`. The engine binary and its arguments are the shell's
//! positional parameters, never parsed as shell text.
//!
//! **Limits** ([`Cgroups::prepare`], before the move): `memory.max` is the size's memory, `memory.swap.max` is `0`
//! (else the size is not the member's footprint), `memory.oom.group` is `1` (an OOM kill ends the whole member,
//! not the engine alone with its Python workers left), and `cpu.max` is the size's CPU when the `cpu` controller is
//! delegated, `pids.max` is [`PIDS_MAX`] (a fork bomb in customer code stops at the member) and
//! `cgroup.max.depth` is [`DEPTH`] (so the walks of [`Cgroups::contains`] and [`Cgroups::remove`] are complete)
//! *(readings mine, CS15)*. The cgroup also charges page cache, so the engine's own limit (in the
//! member's engine settings) must sit below `memory.max`.
//!
//! **Ending.** `cgroup.kill` ends every process of the member's cgroup and its descendants at once, whoever's child
//! they are, so the leftover children of an adopted member end too (CS11's gap); a process that only left its
//! process group (`setsid`) does not escape it. Customer code runs as `platformd`'s user and could write another
//! `cgroup.procs` of the delegated subtree (`separates_customer_code = false` says so): an engine found outside its
//! member's cgroup is not adopted and is not signalled.
//!
//! **The log writer's own cgroup** (`sandboxes.md` "The log writer", "The end, in order"): a member's
//! `krishiv-logwriter` (`local/writer.rs`) runs beside it in `<subtree>/i-<install>/w-<member>/`
//! ([`Cgroups::writers`]), entered through the same trampoline, so the member's `cgroup.kill` never ends its
//! writer (the writer drains the ended pipe after it), and the writer's end past its 5 s is that cgroup's
//! `cgroup.kill`, never a signal to a pid. Its limits ([`Cgroups::prepare_writer`]): `memory.max`
//! [`WRITER_MEMORY`]: [`WRITER_OWN`] for the writer (one line, at most 64 KiB in a log ring and 1 MiB in an event
//! ring, and its buffers; and each segment's overshoot, see [`RING_BYTES`]) plus [`RING_BYTES`], the whole ring,
//! whose pages are charged to the writer: dirty segment pages are not reclaimed as fast as a flooding member
//! fills them (a 16 MiB limit was OOM-killed on ext4 under 64 MiB of output, "Not checked"), and on `tmpfs` they
//! are never reclaimed with swap off; the ring is bounded, so the limit is too. `memory.swap.max` `0`, `pids.max`
//! [`WRITER_PIDS`] and `cgroup.max.depth` `0` *(readings mine)*.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use uuid::Uuid;

use super::{STOP_POLL, invalid, unavailable};
use crate::backend::{BackendError, MemberId};

/// The shell the trampoline runs in.
const SHELL: &str = "/bin/sh";

/// The trampoline: `$0` is the engine binary, `$1` the member's `cgroup.procs`, the rest the engine's arguments.
const TRAMPOLINE: &str = "p=$1; shift; echo $$ > \"$p\" || exit 125; exec \"$0\" \"$@\"";

/// The exit code of a trampoline whose write into `cgroup.procs` failed (the engine never ran). An engine that
/// itself exits 125 before the first look of the move's poll reads as a failed move too: its start is refused
/// either way, and the log says which. An engine binary removed between `create` and `start` is not this
/// case: the trampoline's `exec` fails with 127, an ordinary early end (a crash to the reconciler), where the form
/// without a cgroup answers `Invalid` from the spawn.
pub(super) const MOVE_FAILED: i32 = 125;

/// Whether a member that ended with `code` at once failed its move: only when the move was not seen and the code
/// is the trampoline's [`MOVE_FAILED`]. An exited task leaves `cgroup.procs` at once, so an engine that ended
/// within the move's first look is not seen moved; any other code is an ordinary end.
pub(super) fn failed_move(moved: bool, code: i32) -> bool {
    !moved && code == MOVE_FAILED
}

/// How deep customer code may nest cgroups under the member's (`cgroup.max.depth`, written by
/// [`Cgroups::prepare`]), so how deep [`Cgroups::contains`] and [`Cgroups::remove`] walk.
const DEPTH: usize = 16;

/// The member's `pids.max`: processes and threads together *(reading mine, CS15)*.
const PIDS_MAX: u32 = 8_192;

/// The log writer's own memory, past its ring (see the module doc) *(reading mine)*. It also carries each
/// segment's overshoot past [`RING_BYTES`]: a cut, or a longer line limit, is checked against that.
const WRITER_OWN: u64 = 16 << 20;

/// The log writer's `memory.max` (see the module doc) *(reading mine)*.
pub(super) const WRITER_MEMORY: u64 = WRITER_OWN + RING_BYTES;

/// A ring's two segments, each with its header rounded up to 64 KiB (any page size; `memory.max` is kept in whole
/// pages). Not counted: the line that takes a segment past its cap before the writer changes segment (up to one
/// line each), which [`WRITER_OWN`] carries.
const RING_BYTES: u64 = 2 * (krishiv_platform_logring::SEGMENT_CAP + (64 << 10));
const _: () = assert!(krishiv_platform_logring::HEADER_LEN <= 64 << 10);

/// The log writer's `pids.max`: it is one thread and starts nothing *(reading mine)*.
const WRITER_PIDS: u32 = 4;

/// The name prefix of a member's cgroup at the install's level.
const MEMBER_PREFIX: &str = "m-";

/// The name prefix of a member's log writer's cgroup at the install's level.
const WRITER_PREFIX: &str = "w-";

/// The `cpu.max` period, in microseconds.
const CPU_PERIOD: u64 = 100_000;

/// The smallest quota the kernel takes, in microseconds.
const CPU_MIN_QUOTA: u64 = 1_000;

/// The delegated subtree the members' cgroups (or, [`Cgroups::writers`], their log writers' cgroups) are made in.
#[derive(Debug, Clone)]
pub(super) struct Cgroups {
    /// This install's level, `<subtree>/i-<install>`: the members' cgroups are made below it.
    root: PathBuf,
    /// Whether the `cpu` controller is delegated, so `cpu.max` is written.
    cpu: bool,
    /// The name prefix of this kind's cgroups ([`MEMBER_PREFIX`] or [`WRITER_PREFIX`]).
    prefix: &'static str,
}

fn not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

impl Cgroups {
    /// The subtree at `root`, checked: a cgroup v2 directory (`cgroup.controllers`, `cgroup.kill`: Linux 5.14),
    /// with the `memory` and `pids` controllers, which are enabled for its children (and `cpu` when it is there).
    /// A subtree that is not usable is a configuration error, never a silent fall back to the form without one.
    /// Then makes this install's level `i-<install>` (an existing one is kept) and enables the same controllers
    /// for its children.
    pub(super) fn open(root: &Path, install: Uuid) -> Result<Self, BackendError> {
        let bad = |what: String| invalid(format!("cgroup {}: {what}", root.display()));
        let controllers = fs::read_to_string(root.join("cgroup.controllers"))
            .map_err(|e| bad(format!("not a cgroup v2 directory ({e})")))?;
        if !root.join("cgroup.kill").exists() {
            return Err(bad("no cgroup.kill (Linux 5.14 or later is needed)".into()));
        }
        let has = |c: &str| controllers.split_ascii_whitespace().any(|w| w == c);
        for needed in ["memory", "pids"] {
            if !has(needed) {
                return Err(bad(format!(
                    "the {needed} controller is not delegated (cgroup.controllers: {:?})",
                    controllers.trim()
                )));
            }
        }
        let cpu = has("cpu");
        let enable = if cpu {
            "+memory +pids +cpu"
        } else {
            "+memory +pids"
        };
        fs::write(root.join("cgroup.subtree_control"), enable).map_err(|e| {
            bad(format!(
                "cannot enable {enable} for its children ({e}; a cgroup that holds processes itself cannot \
                 have children with controllers: `platformd` must run in a cgroup of its own)"
            ))
        })?;
        let level = root.join(format!("i-{install}"));
        match fs::create_dir(&level) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(bad(format!("cannot make {} ({e})", level.display()))),
        }
        fs::write(level.join("cgroup.subtree_control"), enable).map_err(|e| {
            bad(format!(
                "cannot enable {enable} for the children of {} ({e})",
                level.display()
            ))
        })?;
        Ok(Self {
            root: level,
            cpu,
            prefix: MEMBER_PREFIX,
        })
    }

    /// The members' log writers' cgroups at the same level (`w-<member>`, see the module doc): every call on the
    /// value names the writer's cgroup of the member it is given.
    pub(super) fn writers(&self) -> Self {
        Self {
            root: self.root.clone(),
            cpu: self.cpu,
            prefix: WRITER_PREFIX,
        }
    }

    /// The member's cgroup (its writer's, on [`Cgroups::writers`]).
    pub(super) fn path(&self, m: MemberId) -> PathBuf {
        self.root.join(format!("{}{}", self.prefix, m.0))
    }

    /// Makes the member's cgroup (an existing one is kept) and writes its limits (see the module doc).
    pub(super) fn prepare(
        &self,
        m: MemberId,
        memory_bytes: u64,
        cpu_millis: u32,
    ) -> Result<(), BackendError> {
        let dir = self.made(m)?;
        limit(&dir, memory_bytes, PIDS_MAX, DEPTH)?;
        if self.cpu && cpu_millis > 0 {
            let quota = (u64::from(cpu_millis) * (CPU_PERIOD / 1_000)).max(CPU_MIN_QUOTA);
            fs::write(dir.join("cpu.max"), format!("{quota} {CPU_PERIOD}"))
                .map_err(|e| unavailable("cgroup cpu.max", &e))?;
        }
        Ok(())
    }

    /// Makes the member's log writer's cgroup (an existing one is kept) and writes its limits (see the module
    /// doc). Called on [`Cgroups::writers`].
    pub(super) fn prepare_writer(&self, m: MemberId) -> Result<(), BackendError> {
        let dir = self.made(m)?;
        limit(&dir, WRITER_MEMORY, WRITER_PIDS, 0)
    }

    /// The cgroup of `m`, made when it is not there.
    fn made(&self, m: MemberId) -> Result<PathBuf, BackendError> {
        let dir = self.path(m);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(unavailable("cgroup", &e)),
        }
        Ok(dir)
    }

    /// The command that runs `binary` with `args` inside the member's cgroup (the trampoline, see the module doc).
    pub(super) fn command<A: AsRef<OsStr>>(
        &self,
        m: MemberId,
        binary: &Path,
        args: &[A],
    ) -> Command {
        let mut c = Command::new(SHELL);
        c.arg("-c")
            .arg(TRAMPOLINE)
            .arg(binary)
            .arg(self.path(m).join("cgroup.procs"))
            .args(args);
        c
    }

    /// Whether `pid` is in the member's cgroup or one below it.
    pub(super) fn contains(&self, m: MemberId, pid: i32) -> Result<bool, BackendError> {
        contains(&self.path(m), pid, 0)
    }

    /// `cgroup.kill`: ends every process of the member's cgroup and the ones below it. A cgroup that is gone is
    /// not an error.
    pub(super) fn kill(&self, m: MemberId) -> Result<(), BackendError> {
        match fs::write(self.path(m).join("cgroup.kill"), "1") {
            Ok(()) => Ok(()),
            Err(e) if not_found(&e) => Ok(()),
            Err(e) => Err(unavailable("cgroup.kill", &e)),
        }
    }

    /// Whether a process is left in the member's cgroup or one below it (`cgroup.events`).
    pub(super) fn populated(&self, m: MemberId) -> Result<bool, BackendError> {
        match fs::read_to_string(self.path(m).join("cgroup.events")) {
            Ok(events) => Ok(events.lines().any(|l| l.trim() == "populated 1")),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(unavailable("cgroup.events", &e)),
        }
    }

    /// `cgroup.kill`, then waits up to `limit` for the cgroup to be empty.
    pub(super) async fn kill_and_wait(
        &self,
        m: MemberId,
        limit: Duration,
    ) -> Result<bool, BackendError> {
        if !self.populated(m)? {
            return Ok(true);
        }
        self.kill(m)?;
        let mut waited = Duration::ZERO;
        while self.populated(m)? {
            if waited >= limit {
                return Ok(false);
            }
            tokio::time::sleep(STOP_POLL).await;
            waited += STOP_POLL;
        }
        Ok(true)
    }

    /// As [`Cgroups::kill_and_wait`], blocking: for the sweep of `LocalBackend::new`, which is not async.
    pub(super) fn kill_and_wait_blocking(
        &self,
        m: MemberId,
        limit: Duration,
    ) -> Result<bool, BackendError> {
        if !self.populated(m)? {
            return Ok(true);
        }
        self.kill(m)?;
        let mut waited = Duration::ZERO;
        while self.populated(m)? {
            if waited >= limit {
                return Ok(false);
            }
            std::thread::sleep(STOP_POLL);
            waited += STOP_POLL;
        }
        Ok(true)
    }

    /// Removes the member's cgroup and the empty ones customer code made below it; one that is gone is not an
    /// error. The cgroup must be empty ([`Cgroups::kill_and_wait`]).
    pub(super) fn remove(&self, m: MemberId) -> Result<(), BackendError> {
        remove(&self.path(m), 0).map_err(|e| unavailable("remove cgroup", &e))
    }

    /// The members that have a cgroup of this kind at this install's level.
    pub(super) fn members(&self) -> Result<Vec<MemberId>, BackendError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(|e| unavailable("cgroup list", &e))? {
            let entry = entry.map_err(|e| unavailable("cgroup list", &e))?;
            if let Some(m) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix(self.prefix))
                .and_then(|n| Uuid::parse_str(n).ok())
            {
                out.push(MemberId(m));
            }
        }
        out.sort();
        Ok(out)
    }
}

/// Writes a cgroup's limits: `memory.max`, `memory.swap.max` 0 (where the kernel accounts swap), `memory.oom.group`
/// 1, `pids.max` and `cgroup.max.depth`.
fn limit(dir: &Path, memory_bytes: u64, pids: u32, depth: usize) -> Result<(), BackendError> {
    let write = |name: &str, value: &str| {
        fs::write(dir.join(name), value).map_err(|e| unavailable(&format!("cgroup {name}"), &e))
    };
    write("memory.max", &memory_bytes.to_string())?;
    // Absent where the kernel has no swap accounting: then there is no swap to limit.
    if dir.join("memory.swap.max").exists() {
        write("memory.swap.max", "0")?;
    }
    write("memory.oom.group", "1")?;
    write("pids.max", &pids.to_string())?;
    write("cgroup.max.depth", &depth.to_string())
}

/// The cgroups directly below `dir` (its subdirectories: the interface files are files).
fn below(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            out.push(entry.path());
        }
    }
    Ok(out)
}

fn contains(dir: &Path, pid: i32, depth: usize) -> Result<bool, BackendError> {
    let procs = match fs::read_to_string(dir.join("cgroup.procs")) {
        Ok(procs) => procs,
        Err(e) if not_found(&e) => return Ok(false),
        Err(e) => return Err(unavailable("cgroup.procs", &e)),
    };
    if procs.lines().any(|l| l.trim().parse() == Ok(pid)) {
        return Ok(true);
    }
    if depth >= DEPTH {
        return Ok(false);
    }
    let subs = match below(dir) {
        Ok(subs) => subs,
        Err(e) if not_found(&e) => return Ok(false),
        Err(e) => return Err(unavailable("cgroup list", &e)),
    };
    for sub in subs {
        if contains(&sub, pid, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Deepest first: a cgroup is removed with `rmdir`, and only once it has no cgroup below it.
fn remove(dir: &Path, depth: usize) -> io::Result<()> {
    if depth < DEPTH {
        match below(dir) {
            Ok(subs) => {
                for sub in subs {
                    remove(&sub, depth + 1)?;
                }
            }
            Err(e) if not_found(&e) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if not_found(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// A plain directory standing in for a subtree: the trampoline only writes a file named `cgroup.procs`.
    /// Made with `mkdir` mode 0700, which fails when the name exists: nobody else can have placed or opened it.
    fn scratch() -> io::Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt as _;
        // A test-only scratch directory, created exclusively (0700, failing on an existing name); no security
        // decision reads it.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let dir = std::env::temp_dir().join(format!(
            "krishiv-cgroup-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(dir)
    }

    #[test]
    fn the_trampoline_writes_its_pid_then_runs_the_engine_with_its_arguments_unparsed()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = scratch()?;
        let cg = Cgroups {
            root: root.clone(),
            cpu: false,
            prefix: MEMBER_PREFIX,
        };
        let m = MemberId(Uuid::from_u128(7));
        fs::create_dir(cg.path(m))?;
        fs::write(cg.path(m).join("cgroup.procs"), "")?;
        let args = ["printf", "%s|", "a b", "$(echo no)", "\"q\"; exit 3"].map(str::to_owned);
        let out = cg
            .command(m, Path::new("/usr/bin/env"), &args)
            .stdout(Stdio::piped())
            .spawn()?;
        let pid = out.id();
        let out = out.wait_with_output()?;
        let written = fs::read_to_string(cg.path(m).join("cgroup.procs"))?;
        fs::remove_dir_all(&root)?;
        assert!(out.status.success(), "{:?}", out.status);
        assert_eq!(
            String::from_utf8(out.stdout)?,
            "a b|$(echo no)|\"q\"; exit 3|"
        );
        assert_eq!(
            written.trim(),
            pid.to_string(),
            "the shell's pid is the engine's"
        );
        Ok(())
    }

    #[test]
    fn prepare_bounds_the_depth_the_walks_cover_and_the_pids()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = scratch()?;
        let cg = Cgroups {
            root: root.clone(),
            cpu: true,
            prefix: MEMBER_PREFIX,
        };
        let m = MemberId(Uuid::from_u128(11));
        cg.prepare(m, 1 << 30, 1_500)?;
        let read = |name: &str| fs::read_to_string(cg.path(m).join(name));
        let got = (
            read("cgroup.max.depth")?,
            read("pids.max")?,
            read("memory.max")?,
            read("cpu.max")?,
        );
        // The deepest cgroup the kernel then allows is still walked: a pid there is found, and remove empties it.
        // Every level of a real cgroup has its `cgroup.procs`; the scratch tree's levels get one each.
        fs::write(cg.path(m).join("cgroup.procs"), "")?;
        let mut levels = vec![cg.path(m)];
        for i in 0..DEPTH {
            let next = levels[i].join(format!("c{i}"));
            fs::create_dir(&next)?;
            fs::write(next.join("cgroup.procs"), "")?;
            levels.push(next);
        }
        fs::write(levels[DEPTH].join("cgroup.procs"), "21\n")?;
        let found = cg.contains(m, 21)?;
        // `rmdir` of a real cgroup ignores its interface files; a scratch directory needs them gone first.
        for level in &levels {
            fs::remove_file(level.join("cgroup.procs"))?;
        }
        for name in [
            "cgroup.max.depth",
            "pids.max",
            "memory.max",
            "cpu.max",
            "memory.oom.group",
        ] {
            fs::remove_file(cg.path(m).join(name))?;
        }
        let removed = cg.remove(m).map(|()| !cg.path(m).exists());
        fs::remove_dir_all(&root)?;
        assert_eq!(got.0, DEPTH.to_string());
        assert_eq!(got.1, PIDS_MAX.to_string());
        assert_eq!(got.2, (1u64 << 30).to_string());
        assert_eq!(got.3, "150000 100000");
        assert!(found, "a pid at the deepest allowed level is found");
        assert!(matches!(removed, Ok(true)), "{removed:?}");
        Ok(())
    }

    #[test]
    fn only_an_unseen_move_with_the_trampolines_code_is_a_failed_move() {
        assert!(failed_move(false, MOVE_FAILED));
        // Seen moved: the engine ran and ended with 125 itself.
        assert!(!failed_move(true, MOVE_FAILED));
        // Not seen moved because it ended first: an ordinary end, whatever else the code is.
        for code in [0, 1, 127, 137] {
            assert!(!failed_move(false, code), "{code}");
            assert!(!failed_move(true, code), "{code}");
        }
    }

    #[test]
    fn a_failed_move_ends_before_the_engine_runs() -> Result<(), Box<dyn std::error::Error>> {
        let root = scratch()?;
        let cg = Cgroups {
            root: root.clone(),
            cpu: false,
            prefix: MEMBER_PREFIX,
        };
        let m = MemberId(Uuid::from_u128(8));
        // A directory where `cgroup.procs` should be: the write fails.
        fs::create_dir_all(cg.path(m).join("cgroup.procs"))?;
        let ran = root.join("ran");
        let out = cg
            .command(
                m,
                Path::new("/usr/bin/env"),
                &["touch".to_owned(), ran.display().to_string()],
            )
            .stderr(Stdio::null())
            .output()?;
        let engine_ran = ran.exists();
        fs::remove_dir_all(&root)?;
        assert_eq!(out.status.code(), Some(MOVE_FAILED));
        assert!(!engine_ran, "the engine ran outside its cgroup");
        Ok(())
    }

    #[test]
    fn contains_looks_below_and_members_reads_only_member_cgroups()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = scratch()?;
        let cg = Cgroups {
            root: root.clone(),
            cpu: false,
            prefix: MEMBER_PREFIX,
        };
        let m = MemberId(Uuid::from_u128(9));
        let below = cg.path(m).join("made-by-customer-code");
        fs::create_dir_all(&below)?;
        fs::write(cg.path(m).join("cgroup.procs"), "11\n12\n")?;
        fs::write(below.join("cgroup.procs"), "13\n")?;
        fs::create_dir(root.join("elsewhere"))?;
        fs::create_dir(root.join("m-not-a-uuid"))?;
        let found = (
            cg.contains(m, 12)?,
            cg.contains(m, 13)?,
            cg.contains(m, 14)?,
            cg.contains(MemberId(Uuid::from_u128(10)), 11)?,
            cg.members()?,
        );
        fs::remove_dir_all(&root)?;
        assert_eq!(found, (true, true, false, false, vec![m]));
        Ok(())
    }
}
