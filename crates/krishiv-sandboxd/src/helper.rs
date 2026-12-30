// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The file helper: one operation on the files of the sandbox, as the sandbox's user and behind its limits.
//!
//! Without an argument it takes one request of the data channel (a put, a get or a list); with `identity <folder>` it
//! takes the frames that fill the identity directory. It reads frames from its standard input and answers on its
//! standard output. User code can do all that it does, so nothing it answers is trusted by the agent.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, StdinLock, StdoutLock, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use krishiv_sandbox_protocol::{
    Bytes, ChannelFrame, ControlReply, ControlRequest, DataReply, DataRequest, Entry, EntryKind,
    GetFile, ListFiles, PutFile, Refusal, RefusalCode, decode, encode,
};
use rustix::process::DumpableBehavior;

use crate::channel::refusal;
use crate::data::PIECE;

/// Entries in one frame: as many of the longest names as fit.
const ENTRIES: usize = 100;

/// Runs the helper and returns its exit code. A refusal is an answer, and not a failure.
pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> u8 {
    // The identity files pass through this process, which runs as the user code's user.
    if rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable).is_err() {
        return crate::NOT_RUN;
    }
    let mut channel = Channel {
        input: io::stdin().lock(),
        output: io::stdout().lock(),
        buffer: Vec::new(),
    };
    let answered = match (args.next(), args.next(), args.next()) {
        (None, ..) => match files(&mut channel) {
            Ok(()) => channel.send(&DataReply::Done),
            Err(r) => channel.send(&DataReply::Refused(r)),
        },
        (Some(mode), Some(dir), None) if mode == "identity" => {
            match identity(&mut channel, Path::new(&dir)) {
                Ok(()) => channel.send(&ControlReply::Done),
                Err(r) => channel.send(&ControlReply::Refused(r)),
            }
        }
        _ => return crate::usage(),
    };
    if answered.is_ok() { 0 } else { crate::NOT_RUN }
}

struct Channel {
    input: StdinLock<'static>,
    output: StdoutLock<'static>,
    buffer: Vec<u8>,
}

impl Channel {
    /// The next frame; `None` at the end of the input.
    fn next<F: ChannelFrame>(&mut self) -> Result<Option<F>, Refusal> {
        loop {
            let frame = decode::<F>(&self.buffer)
                .map_err(|e| refusal(RefusalCode::Invalid, e.to_string()))?;
            if let Some((frame, used)) = frame {
                self.buffer.drain(..used);
                return Ok(Some(frame));
            }
            let mut piece = vec![0; PIECE];
            let n = self
                .input
                .read(&mut piece)
                .map_err(|e| failed("the request cannot be read", &e))?;
            if n == 0 {
                return Ok(None);
            }
            self.buffer
                .extend_from_slice(piece.get(..n).unwrap_or_default());
        }
    }

    fn send<F: ChannelFrame>(&mut self, frame: &F) -> Result<(), Refusal> {
        let bytes = encode(frame).map_err(|e| refusal(RefusalCode::Internal, e.to_string()))?;
        let sent = self
            .output
            .write_all(&bytes)
            .and_then(|()| self.output.flush());
        sent.map_err(|e| failed("the answer cannot be sent", &e))
    }
}

/// What an error of the file system is to the caller. The text has the kind only, never a path.
fn failed(what: &str, e: &io::Error) -> Refusal {
    let code = match e.kind() {
        io::ErrorKind::NotFound => RefusalCode::NotFound,
        io::ErrorKind::PermissionDenied
        | io::ErrorKind::IsADirectory
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::InvalidFilename
        | io::ErrorKind::ReadOnlyFilesystem => RefusalCode::Invalid,
        _ => RefusalCode::Internal,
    };
    refusal(code, format!("{what}: {}", e.kind()))
}

fn files(channel: &mut Channel) -> Result<(), Refusal> {
    match channel.next::<DataRequest>()? {
        Some(DataRequest::Put(request)) => put(channel, &request),
        Some(DataRequest::Get(request)) => get(channel, &request),
        Some(DataRequest::List(request)) => list(channel, &request),
        _ => Err(refusal(
            RefusalCode::Invalid,
            "a file operation must come first",
        )),
    }
}

/// A file that takes the place of another at once, or is removed when it is dropped before.
struct Replacement {
    file: File,
    temporary: PathBuf,
    target: PathBuf,
    placed: bool,
}

impl Replacement {
    fn new(target: &Path) -> io::Result<Self> {
        let (Some(folder), Some(name)) = (target.parent(), target.file_name()) else {
            return Err(io::ErrorKind::InvalidFilename.into());
        };
        // Two puts to the same path run in two processes, so the id keeps them apart. The name stays short: the
        // target's own may already be as long as a name can be.
        let id = std::process::id();
        for n in 0..100 {
            let temporary = folder.join(format!(".krishiv-put-{id}-{n}"));
            let opened = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary);
            match opened {
                Ok(file) => {
                    return Ok(Self {
                        file,
                        temporary,
                        target: folder.join(name),
                        placed: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Puts the file in its place. A link there is replaced itself, and not what it points to.
    fn place(mut self, mode: u32) -> io::Result<()> {
        self.file
            .set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
        std::fs::rename(&self.temporary, &self.target)?;
        self.placed = true;
        Ok(())
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if !self.placed {
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

fn put(channel: &mut Channel, request: &PutFile) -> Result<(), Refusal> {
    let write = |e: io::Error| failed("the file cannot be written", &e);
    let path = Path::new(&request.path);
    // The home, where this process started, is empty at first: the caller cannot make a folder in it.
    if let (true, Some(folder)) = (path.is_relative(), path.parent()) {
        std::fs::create_dir_all(folder).map_err(write)?;
    }
    let mut new = Replacement::new(path).map_err(write)?;
    let mut left = request.size;
    loop {
        match channel.next::<DataRequest>()? {
            Some(DataRequest::Chunk(Bytes(bytes))) => {
                let n = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                left = left.checked_sub(n).ok_or_else(|| {
                    refusal(RefusalCode::Invalid, "more bytes came than were announced")
                })?;
                new.file.write_all(&bytes).map_err(write)?;
            }
            Some(DataRequest::End) if left == 0 => return new.place(request.mode).map_err(write),
            _ => {
                return Err(refusal(
                    RefusalCode::Invalid,
                    "the file's bytes did not all come",
                ));
            }
        }
    }
}

fn get(channel: &mut Channel, request: &GetFile) -> Result<(), Refusal> {
    let read = |e: io::Error| failed("the file cannot be read", &e);
    let too_large = || refusal(RefusalCode::TooLarge, "the file is larger than asked for");
    // Without O_NONBLOCK, opening a named pipe would wait for a writer.
    let nonblock = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or_default();
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nonblock)
        .open(&request.path)
        .map_err(read)?;
    let metadata = file.metadata().map_err(read)?;
    if !metadata.is_file() {
        return Err(refusal(RefusalCode::Invalid, "this is not a regular file"));
    }
    if metadata.len() > request.max_size {
        return Err(too_large());
    }
    let mut left = request.max_size;
    let mut piece = vec![0; PIECE];
    loop {
        let n = match file.read(&mut piece) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(read(e)),
        };
        // It may grow while it is read.
        left = left
            .checked_sub(u64::try_from(n).unwrap_or(u64::MAX))
            .ok_or_else(too_large)?;
        let bytes = piece.get(..n).unwrap_or_default().to_vec();
        channel.send(&DataReply::Chunk(Bytes(bytes)))?;
    }
}

fn list(channel: &mut Channel, request: &ListFiles) -> Result<(), Refusal> {
    let read = |e: io::Error| failed("the folder cannot be read", &e);
    let max = usize::try_from(request.max_entries).unwrap_or(usize::MAX);
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&request.path).map_err(read)? {
        let entry = entry.map_err(read)?;
        // Of the entry itself, not of what a link points to.
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            // Removed since the folder was read.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(read(e)),
        };
        if entries.len() >= max {
            return Err(refusal(
                RefusalCode::TooLarge,
                "the folder holds more than asked for",
            ));
        }
        let kind = metadata.file_type();
        entries.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            kind: if kind.is_file() {
                EntryKind::File
            } else if kind.is_dir() {
                EntryKind::Folder
            } else if kind.is_symlink() {
                EntryKind::Link
            } else {
                EntryKind::Other
            },
            size: metadata.len(),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    while !entries.is_empty() {
        let rest = entries.split_off(entries.len().min(ENTRIES));
        channel.send(&DataReply::Entries(entries))?;
        entries = rest;
    }
    Ok(())
}

/// Takes frames until the input ends. A file's name was checked when its frame was read: it has no folder in it.
fn identity(channel: &mut Channel, dir: &Path) -> Result<(), Refusal> {
    let write = |e: io::Error| failed("an identity file cannot be written", &e);
    while let Some(request) = channel.next::<ControlRequest>()? {
        let ControlRequest::PutIdentity(put) = request else {
            return Err(refusal(
                RefusalCode::Invalid,
                "only identity files are taken",
            ));
        };
        for file in &put.files {
            let target = dir.join(OsStr::new(file.name.as_str()));
            let mut new = Replacement::new(&target).map_err(write)?;
            new.file
                .write_all(file.content.expose().as_bytes())
                .map_err(write)?;
            new.place(0o400).map_err(write)?;
        }
        for name in &put.remove {
            match std::fs::remove_file(dir.join(OsStr::new(name.as_str()))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(write(e)),
                _ => {}
            }
        }
    }
    Ok(())
}
