// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log writer's second pipe: the note of the end.

use std::error::Error;
use std::io::{self, Write as _};
use std::process::Command;

use krishiv_platform_logring::{Closing, NOTE_LEN, make_ring_dir, reader};

type Res<T = ()> = Result<T, Box<dyn Error>>;

/// What the writer leaves of one line of output and of `note` in the second pipe.
fn closing(note: &[u8], flags: &[&str]) -> Res<Closing> {
    let scratch = tempfile::tempdir()?;
    let ring = scratch.path().join("ring");
    make_ring_dir(&ring)?;
    let (output, mut printed) = io::pipe()?;
    let (notes, mut noted) = io::pipe()?;
    let mut writer = Command::new(env!("CARGO_BIN_EXE_krishiv-logwriter"))
        .arg(&ring)
        .args(flags)
        .stdin(output)
        .stdout(notes)
        .spawn()?;
    noted.write_all(note)?;
    printed.write_all(b"a line\n")?;
    drop(printed);
    // `noted` is still open here: the writer may not wait for its end.
    let status = writer.wait()?;
    drop(noted);
    assert!(status.success(), "{status}");
    Ok(reader::closing(&ring)?.ok_or("a finished ring has its end")?)
}

#[test]
fn the_note_of_the_second_pipe_is_kept_with_the_end() -> Res {
    let note = *b"sixteen bytes ok";
    assert_eq!(closing(&note, &["--note-on-stdout"])?.note, Some(note));
    Ok(())
}

#[test]
fn a_missing_or_short_note_leaves_the_end_without_one() -> Res {
    for (note, flags) in [
        (&b""[..], &["--note-on-stdout"][..]),
        (b"short", &["--note-on-stdout"]),
        (&[1; NOTE_LEN], &[]),
    ] {
        assert_eq!(closing(note, flags)?.note, None, "{note:?} {flags:?}");
    }
    Ok(())
}

#[test]
fn an_event_ring_takes_no_note() -> Res {
    let status = Command::new(env!("CARGO_BIN_EXE_krishiv-logwriter"))
        .args(["ring", "--kind", "event", "--note-on-stdout"])
        .status()?;
    assert_eq!(status.code(), Some(2));
    Ok(())
}
