// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-logwriter <ring dir> [--kind log|event] [--note-on-stdout]`: the log writer process (`sandboxes.md`, "The log
//! writer"). The binary is a one-line `main` over [`main`] in the crate that installs it (computes' `src/bin`),
//! so that crate's tests can run it.
//!
//! The launch step makes the ring's directory with [`crate::make_ring_dir`] (a `mkdir` that fails when it
//! exists), then starts the writer as `platformd`'s user with the member's or sandbox's output pipe as its standard
//! input. The writer leaves `platformd`'s session first (`setsid`), so it outlives `platformd` as the member does
//! and no signal to `platformd`'s group or terminal reaches it. It creates the segment files exclusively (a ring
//! has one writer), writes standard input into the ring until the pipe ends, writes the clean-end mark and exits 0.
//!
//! With `--note-on-stdout` its standard **output** is the reading end of a second pipe, on which a sandbox's agent sends
//! one record of [`NOTE_LEN`] bytes: how the work ended. (A standard stream, because a descriptor of any other number
//! cannot be taken over without unsafe code.) The agent holds both pipes, so once the output has ended the record is
//! in the pipe or never comes. It goes into the end mark; a missing or short one leaves the mark without a note.
//!
//! Exit codes: 0 clean end; 2 usage; 3 the segment files exist (a second writer); 4 the ring could not be started;
//! 5 the pipe failed or the last header was not written (no clean-end mark: the writer reads as lost).

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::PathBuf;

use crate::writer::RingWriter;
use crate::{NOTE_LEN, RingKind};

/// Exit code: usage.
pub const USAGE: u8 = 2;
/// Exit code: the segment files exist.
pub const EXISTS: u8 = 3;
/// Exit code: the ring could not be started.
pub const NOT_STARTED: u8 = 4;
/// Exit code: the pipe failed or the clean-end mark was not written.
pub const LOST: u8 = 5;

/// Runs the writer over standard input; `args` without the program name. Returns the exit code.
#[must_use]
pub fn main(args: impl IntoIterator<Item = OsString>) -> u8 {
    let mut args = args.into_iter();
    let Some(dir) = args.next().map(PathBuf::from) else {
        return usage();
    };
    let (mut kind, mut noted) = (RingKind::Log, false);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--kind") => match args.next().as_ref().and_then(|v| v.to_str()) {
                Some("log") => kind = RingKind::Log,
                Some("event") => kind = RingKind::Event,
                _ => return usage(),
            },
            Some("--note-on-stdout") => noted = true,
            _ => return usage(),
        }
    }
    if noted && kind == RingKind::Event {
        return usage(); // an event ring has no end mark to put it in
    }
    // Already a group leader only when started so; any other error leaves it in `platformd`'s session, which
    // is reported and does not stop the writer (losing output would be worse).
    if let Err(e) = rustix::process::setsid() {
        eprintln!("krishiv-logwriter: setsid: {e}");
    }
    let mut writer = match RingWriter::create(&dir, kind) {
        Ok(w) => w,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            eprintln!(
                "krishiv-logwriter: {} holds a ring: a ring is never written by a second writer",
                dir.display()
            );
            return EXISTS;
        }
        Err(e) => {
            eprintln!(
                "krishiv-logwriter: starting the ring in {}: {e}",
                dir.display()
            );
            return NOT_STARTED;
        }
    };
    let mut input = io::stdin().lock();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => writer.push(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("krishiv-logwriter: reading the pipe: {e}");
                return LOST;
            }
        }
    }
    let note = if noted { read_note() } else { None };
    match writer.finish_with(note) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("krishiv-logwriter: writing the clean-end mark: {e}");
            LOST
        }
    }
}

/// The record on the second pipe. Never waits: some other holder of the pipe must not keep the writer from its mark.
fn read_note() -> Option<[u8; NOTE_LEN]> {
    let pipe = rustix::stdio::stdout();
    let mut note = [0u8; NOTE_LEN];
    let read = rustix::fs::fcntl_getfl(pipe)
        .and_then(|f| rustix::fs::fcntl_setfl(pipe, f | rustix::fs::OFlags::NONBLOCK))
        .and_then(|()| rustix::io::read(pipe, &mut note));
    match read {
        Ok(NOTE_LEN) => Some(note),
        Ok(0) | Err(rustix::io::Errno::AGAIN) => None,
        Ok(n) => {
            eprintln!("krishiv-logwriter: a note of {n} bytes is not one");
            None
        }
        Err(e) => {
            eprintln!("krishiv-logwriter: reading the note: {e}");
            None
        }
    }
}

fn usage() -> u8 {
    eprintln!("usage: krishiv-logwriter <ring dir> [--kind log|event] [--note-on-stdout]");
    USAGE
}
