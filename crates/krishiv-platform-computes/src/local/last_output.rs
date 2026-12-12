// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The end of a member's stderr file, for the reason of a failed start.

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use rustix::fs::OFlags;

/// How much of the file's end is read.
const TAIL_BYTES: u64 = 4096;
/// How many lines are kept, the last ones.
const LINES: usize = 3;
/// How long the answer is at most, in characters.
const CHARS: usize = 600;

/// The last [`LINES`] lines with text of the file at `path`, joined by `; `, without control characters and at most
/// [`CHARS`] long. The end is kept, because the newest line is usually the error. `None` when there are none or the
/// file does not read. Follows no link and reads a regular file only.
pub(super) fn read(path: &Path) -> Option<String> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits();
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags).ok()?)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    file.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
    let text = String::from_utf8_lossy(&tail);
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .map(|l| l.replace(char::is_control, " ").trim().to_owned())
        .filter(|l| !l.is_empty())
        .take(LINES)
        .collect();
    lines.reverse();
    let joined = lines.join("; ");
    let cut = joined.chars().count().saturating_sub(CHARS);
    (!joined.is_empty()).then(|| joined.chars().skip(cut).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_lines_bounded_and_without_control_characters() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("stderr.log");
        assert_eq!(read(&file), None, "no file");
        fs::write(&file, "\n \n")?;
        assert_eq!(read(&file), None, "no text");
        fs::write(&file, "one\ntwo\n\nthree\u{1b}[0m\nfour\n")?;
        assert_eq!(read(&file).as_deref(), Some("two; three [0m; four"));
        fs::write(&file, "x".repeat(10_000))?;
        assert_eq!(read(&file).map(|t| t.len()), Some(CHARS));
        let long = format!("{} first\n{} the error\n", "a".repeat(500), "b".repeat(500));
        fs::write(&file, long)?;
        let text = read(&file).unwrap_or_default();
        assert_eq!(text.chars().count(), CHARS);
        assert!(
            text.contains(" first; b") && text.ends_with("b the error"),
            "{text}"
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link)?;
        assert_eq!(read(&link), None, "a link is not followed");
        assert_eq!(read(dir.path()), None, "a folder");
        dir.close()
    }
}
