// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! File operations of the data channel.

use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;

use krishiv_sandbox_protocol::{
    Bytes, DataReply, DataRequest, EntryKind, GetFile, ListFiles, PutFile, RefusalCode,
};

use rustix::process::{Pid, Signal, kill_process};

use crate::support::{CONTROL, Sandbox, refused, runs, until};

fn put(sandbox: &Sandbox, path: &str, size: u64, pieces: &[&[u8]]) -> Option<DataReply> {
    sandbox.data().put(file(path, size), pieces)
}

fn file(path: &str, size: u64) -> PutFile {
    PutFile {
        path: path.to_owned(),
        size,
        mode: 0o640,
    }
}

fn get(sandbox: &Sandbox, path: &str, max_size: u64) -> Result<Vec<u8>, RefusalCode> {
    let mut connection = sandbox.data();
    let path = path.to_owned();
    connection.send(&DataRequest::Get(GetFile { path, max_size }));
    let mut content = Vec::new();
    loop {
        match connection.next().unwrap() {
            DataReply::Chunk(Bytes(b)) => content.extend(b),
            DataReply::Done => return Ok(content),
            DataReply::Refused(refusal) => return Err(refusal.code),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_file_goes_in_and_comes_back() {
    let sandbox = Sandbox::ready();
    // Only the sandbox's user can open either.
    sandbox.sh("mkdir -m 0700 closed").ok();
    let path = sandbox.text("home/closed/data");
    let content: Vec<u8> = (0..300_000_u32).flat_map(u32::to_le_bytes).collect();
    let pieces: Vec<&[u8]> = content.chunks(65_536).collect();
    let size = u64::try_from(content.len()).unwrap();
    assert_eq!(put(&sandbox, &path, size, &pieces), Some(DataReply::Done));
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
    sandbox.sh("chmod 0600 closed/data").ok();
    assert!(get(&sandbox, &path, size).unwrap() == content);
    assert_eq!(get(&sandbox, &path, size - 1), Err(RefusalCode::TooLarge));
}

#[test]
fn a_put_that_does_not_finish_leaves_the_old_file() {
    let sandbox = Sandbox::ready();
    let path = sandbox.text("home/data");
    assert_eq!(put(&sandbox, &path, 3, &[b"old"]), Some(DataReply::Done));
    refused(put(&sandbox, &path, 9, &[b"new"]), RefusalCode::Invalid);
    refused(put(&sandbox, &path, 2, &[b"new"]), RefusalCode::Invalid);
    assert_eq!(get(&sandbox, &path, 100), Ok(b"old".to_vec()));
    assert_eq!(sandbox.sh("ls -A").ok(), "data\n");
}

#[test]
fn a_folder_is_listed() {
    let sandbox = Sandbox::ready();
    sandbox
        .sh("mkdir folder; printf abc > file; ln -s file link")
        .ok();
    let list = |path: String, max_entries| {
        let mut connection = sandbox.data();
        connection.send(&DataRequest::List(ListFiles { path, max_entries }));
        let mut all = Vec::new();
        loop {
            match connection.next().unwrap() {
                DataReply::Entries(entries) => all.extend(entries),
                DataReply::Done => return Ok(all),
                DataReply::Refused(refusal) => return Err(refusal.code),
                other => panic!("{other:?}"),
            }
        }
    };
    let mut entries = list(sandbox.text("home"), 10).unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let seen: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    let expected = [
        ("file", EntryKind::File),
        ("folder", EntryKind::Folder),
        ("link", EntryKind::Link),
    ];
    assert_eq!(seen, expected);
    assert_eq!(entries.first().unwrap().size, 3);
    assert_eq!(
        list(sandbox.text("home/none"), 10),
        Err(RefusalCode::NotFound)
    );
    assert_eq!(list(sandbox.text("outside"), 10), Err(RefusalCode::Invalid));
}

#[test]
fn a_link_does_not_lead_out_of_the_sandbox() {
    let sandbox = Sandbox::ready();
    let secret = sandbox.path("outside/secret");
    symlink(&secret, sandbox.path("home/link")).unwrap();
    symlink(sandbox.path("outside"), sandbox.path("home/folder")).unwrap();
    let through = [
        sandbox.text("home/link"),
        sandbox.text("home/folder/secret"),
        sandbox.text("outside/secret"),
    ];
    sandbox.sh("printf inside > file; ln -s file allowed").ok();
    assert_eq!(
        get(&sandbox, &sandbox.text("home/allowed"), 100),
        Ok(b"inside".to_vec())
    );
    for path in &through {
        assert_eq!(
            get(&sandbox, path, 100),
            Err(RefusalCode::Invalid),
            "{path}"
        );
    }
    refused(
        put(&sandbox, &sandbox.text("home/folder/secret"), 1, &[b"x"]),
        RefusalCode::Invalid,
    );
    assert_eq!(
        std::fs::read_to_string(secret).unwrap(),
        "not for user code"
    );
}

#[test]
fn a_relative_path_is_one_in_the_home() {
    let sandbox = Sandbox::ready();
    let done = Some(DataReply::Done);
    assert_eq!(put(&sandbox, "a/b/data", 3, &[b"new"]), done);
    assert_eq!(put(&sandbox, "a/b/more", 4, &[b"more"]), done);
    assert_eq!(put(&sandbox, "top", 3, &[b"top"]), done);
    assert_eq!(sandbox.sh("cat a/b/data a/b/more top").ok(), "newmoretop");
    assert_eq!(get(&sandbox, "a/b/data", 3), Ok(b"new".to_vec()));
    assert_eq!(get(&sandbox, "a/none", 3), Err(RefusalCode::NotFound));
    // An absolute path makes no folder.
    let absent = sandbox.text("home/none/data");
    refused(put(&sandbox, &absent, 1, &[b"x"]), RefusalCode::NotFound);
}

#[test]
fn a_relative_path_only_goes_down() {
    let sandbox = Sandbox::ready();
    for path in [
        "",
        ".",
        "..",
        "../outside/secret",
        "a/../../outside/secret",
        "a//b",
        "a/",
        "./a",
        "a\0b",
    ] {
        let refusal = Err(RefusalCode::Invalid);
        assert_eq!(get(&sandbox, path, 100), refusal, "{path:?}");
        refused(put(&sandbox, path, 1, &[b"x"]), RefusalCode::Invalid);
    }
    symlink(sandbox.path("outside"), sandbox.path("home/folder")).unwrap();
    for path in ["folder/secret", "folder/new/file"] {
        refused(put(&sandbox, path, 1, &[b"x"]), RefusalCode::Invalid);
    }
    assert!(!sandbox.path("outside/new").exists());
}

/// User code decides what is in the home, and may read more than the home: a link must not hand that out as a file of
/// the home.
#[test]
fn a_relative_path_follows_no_link() {
    let readable = tempfile::tempdir().unwrap();
    std::fs::write(readable.path().join("data"), "of a mount").unwrap();
    let mount = readable.path().to_owned();
    let sandbox = Sandbox::start(|c| c.limits.read.push(mount));
    sandbox.first_control().give_identity();
    sandbox.sh("mkdir real; printf mine > real/data").ok();
    for (target, link) in [
        (sandbox.path("identity/token"), "token"),
        (sandbox.path("identity"), "identity"),
        (readable.path().join("data"), "file"),
        (readable.path().to_owned(), "mount"),
        (PathBuf::from("real/data"), "own"),
        (PathBuf::from("real"), "folder"),
    ] {
        symlink(target, sandbox.path("home").join(link)).unwrap();
    }
    // User code itself reads through them.
    assert_eq!(
        sandbox.sh("cat token mount/data").ok(),
        "the-first-tokenof a mount"
    );
    for path in [
        "token",
        "identity/token",
        "file",
        "mount/data",
        "own",
        "folder/data",
    ] {
        assert_eq!(
            get(&sandbox, path, 100),
            Err(RefusalCode::Invalid),
            "{path}"
        );
    }
    assert_eq!(get(&sandbox, "real/data", 100), Ok(b"mine".to_vec()));
    refused(
        put(&sandbox, "folder/data", 1, &[b"x"]),
        RefusalCode::Invalid,
    );
    // A link in the file's own place is replaced, and not what it leads to.
    assert_eq!(put(&sandbox, "own", 3, &[b"new"]), Some(DataReply::Done));
    assert_eq!(sandbox.sh("cat own real/data").ok(), "newmine");
}

#[test]
fn a_folder_is_listed_by_its_absolute_path_only() {
    let sandbox = Sandbox::ready();
    let mut connection = sandbox.data();
    connection.send(&DataRequest::List(ListFiles {
        path: "folder".to_owned(),
        max_entries: 1,
    }));
    refused(connection.next(), RefusalCode::Invalid);
}

/// The command of a task starts with the identity, so its files come before.
#[test]
fn a_file_goes_in_before_the_identity_and_nothing_comes_out() {
    let sandbox = Sandbox::start(|_| ());
    let mut first = sandbox.first_control();
    let early = |path: &str| {
        let mut connection = sandbox.connect();
        let reply = connection.open_data_with(Some(CONTROL));
        assert!(matches!(reply, DataReply::Opened(_)), "{reply:?}");
        connection.put(file(path, 3), &[b"new"])
    };
    // Only who shows the control credential.
    refused(
        put(&sandbox, "in/data", 3, &[b"new"]),
        RefusalCode::NotReady,
    );
    assert!(!sandbox.path("home/in").exists());
    assert_eq!(early("in/data"), Some(DataReply::Done));
    assert_eq!(get(&sandbox, "in/data", 3), Err(RefusalCode::NotReady));
    // Only into the home.
    let absolute = sandbox.text("home/more");
    refused(early(&absolute), RefusalCode::NotAllowed);
    assert!(!sandbox.path("home/more").exists());
    first.give_identity();
    assert_eq!(get(&sandbox, "in/data", 3), Ok(b"new".to_vec()));
}

/// The helper process of an operation that has begun.
fn helper(sandbox: &Sandbox) -> Pid {
    let program = env!("CARGO_BIN_EXE_krishiv-sandbox-files");
    until(|| {
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .find_map(|entry| {
                let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
                let status = std::fs::read_to_string(entry.path().join("status")).ok()?;
                let parent = status.lines().find_map(|l| l.strip_prefix("PPid:"))?;
                let command = std::fs::read(entry.path().join("cmdline")).ok()?;
                let ours = parent.trim() == sandbox.pid().to_string()
                    && command.starts_with(program.as_bytes());
                ours.then(|| Pid::from_raw(pid).unwrap())
            })
    })
}

#[test]
fn a_lost_helper_is_said_and_the_next_one_works() {
    let sandbox = Sandbox::ready();
    let path = sandbox.text("home/data");
    let mut connection = sandbox.data();
    connection.send(&DataRequest::Put(PutFile {
        path: path.clone(),
        size: 3,
        mode: 0o600,
    }));
    kill_process(helper(&sandbox), Signal::KILL).unwrap();
    refused(connection.next(), RefusalCode::HelperLost);
    assert_eq!(put(&sandbox, &path, 3, &[b"new"]), Some(DataReply::Done));
}

#[test]
fn a_stopped_helper_ends_with_its_connection() {
    let sandbox = Sandbox::ready();
    let path = sandbox.text("home/data");
    let mut connection = sandbox.data();
    connection.send(&DataRequest::Put(PutFile {
        path,
        size: 3,
        mode: 0o600,
    }));
    let pid = helper(&sandbox);
    kill_process(pid, Signal::STOP).unwrap();
    drop(connection);
    until(|| (!runs(pid.as_raw_nonzero().get().unsigned_abs())).then_some(()));
}

/// A stand-in notes what it was given and becomes the real helper.
#[test]
fn the_helper_has_no_descriptor_but_its_own_three() {
    let sandbox = Sandbox::start(|c| {
        let real = c.helper.clone();
        let stand_in = c.home.join("helper");
        let script = format!(
            "#!/bin/sh\nls /proc/self/fd 2>/dev/null > '{}/fds' || true\nexec '{}' \"$@\"\n",
            c.home.display(),
            real.display()
        );
        std::fs::write(&stand_in, script).unwrap();
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
        c.limits
            .read
            .push(real.parent().map(PathBuf::from).unwrap());
        c.helper = stand_in;
    });
    sandbox.first_control().give_identity();
    let path = sandbox.text("home/data");
    assert_eq!(put(&sandbox, &path, 3, &[b"new"]), Some(DataReply::Done));
    // The fourth is the listing's.
    let fds = std::fs::read_to_string(sandbox.path("home/fds")).unwrap();
    assert_eq!(fds.lines().collect::<Vec<_>>(), ["0", "1", "2", "3"]);
}
