// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The bounded buffer file beside the event file, for while `platformd` is away.
//!
//! Lines read from the event file go here before they are posted; a line leaves only when ingest accepted it
//! ([`Buffer::ack`]). The file holds at most its capacity of live bytes (256 MiB by default): a line that does
//! not fit is refused, the buffer reports itself full and the caller stops reading the event file (the engine's
//! sink keeps its own rotation), raises [`BUFFER_FULL_METRIC`] and puts [`REASON_BUFFER_FULL`] on the member.
//! Nothing is dropped: a refused line stays with the caller and the reader does not move past it.
//!
//! On disk an entry is `<generation> <line> <text>\n` (the text is one JSON line, so it holds no `\n`), or
//! `<generation>+<lost> <line> <text>\n` when segments were lost before it ([`Line::lost_before`]): the number is
//! in the line's own entry, so a crash keeps both or neither. Entries rise by (generation, line). `<file>.head` holds the id `<generation> <line>` of the last accepted entry,
//! replaced whole, so it stays right whatever the file's layout (a compaction moves entries, never ids): at
//! [`Buffer::open`] the entries up to it are skipped. A crash between an accepted post and the head's store
//! sends that batch again, which ingest drops by the records' ids. A crash in the middle of an append leaves a
//! part line at the end, cut off at the next open.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::reader::{Line, Position};

/// The default capacity: 256 MiB of live entries.
pub const DEFAULT_CAPACITY: u64 = 256 * 1024 * 1024;

/// The metric raised while the buffer is full.
pub const BUFFER_FULL_METRIC: &str = "krishiv_collector_buffer_full";

/// The reason word put on the member while the buffer is full.
pub const REASON_BUFFER_FULL: &str = "records_buffer_full";

/// The buffer file and its head.
#[derive(Debug)]
pub struct Buffer {
    path: PathBuf,
    capacity: u64,
    file: File,
    /// The byte offset of the first live entry.
    head: u64,
    /// The byte length of the file (the end of the last whole entry).
    end: u64,
    /// The count of live entries.
    entries: usize,
    /// The id of the last entry accepted, and of the last entry pushed (entries rise).
    acked: Position,
    last: Position,
    /// A line was refused since the last [`Buffer::ack`] that made room for it.
    full: bool,
}

impl Buffer {
    /// Opens (or creates) the buffer file at `path` holding at most `capacity` live bytes.
    ///
    /// # Errors
    /// The file or its head cannot be read or written, or an entry is not `<generation> <line> <text>`.
    pub fn open(path: PathBuf, capacity: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        let len = file.metadata()?.len();
        let acked = match fs::read_to_string(head_path(&path)) {
            Ok(s) => parse_position(s.trim())
                .ok_or_else(|| invalid("the buffer head is not `<generation> <line>`"))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Position::default(),
            Err(e) => return Err(e),
        };
        let mut buffer = Self {
            path,
            capacity,
            file,
            head: 0,
            end: 0,
            entries: 0,
            acked,
            last: acked,
            full: false,
        };
        // Skip the accepted entries, count the live ones; a part line at the end (a crash mid-append) is cut off.
        let mut reader = BufReader::new(File::open(&buffer.path)?);
        let mut text = String::new();
        loop {
            text.clear();
            let n = reader.read_line(&mut text)?;
            if n == 0 || !text.ends_with('\n') {
                break;
            }
            let entry = decode(&text)?;
            let id = Position {
                generation: entry.generation,
                line: entry.line,
            };
            buffer.end += n as u64;
            if id <= buffer.acked {
                buffer.head = buffer.end;
            } else {
                buffer.entries += 1;
                buffer.last = id;
            }
        }
        if buffer.end < len {
            buffer.file.set_len(buffer.end)?;
        }
        Ok(buffer)
    }

    /// Appends lines in order, as many as fit; returns how many were taken. A line that does not fit makes the
    /// buffer full: the caller keeps it and the lines after it, and pushes them again after an [`Buffer::ack`].
    ///
    /// # Errors
    /// The file cannot be written, a line is not after the last one pushed, or one line alone is larger than the
    /// capacity (it could never be taken).
    pub fn push(&mut self, lines: &[Line]) -> io::Result<usize> {
        if self.full {
            return Ok(0);
        }
        let mut out = Vec::new();
        let mut taken = 0;
        let mut last = self.last;
        for line in lines {
            let id = Position {
                generation: line.generation,
                line: line.line,
            };
            if id <= last {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "line {}:{} is not after the last one buffered, {}:{}",
                        id.generation, id.line, last.generation, last.line
                    ),
                ));
            }
            let entry = encode(line);
            let size = entry.len() as u64;
            if size > self.capacity {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "a line of {size} bytes is larger than the buffer's {} bytes",
                        self.capacity
                    ),
                ));
            }
            if self.live_bytes() + out.len() as u64 + size > self.capacity {
                self.full = true;
                break;
            }
            out.extend_from_slice(entry.as_bytes());
            taken += 1;
            last = id;
        }
        if out.is_empty() {
            return Ok(taken);
        }
        if self.end + out.len() as u64 > self.capacity {
            self.compact()?;
        }
        self.file.write_all(&out)?;
        self.file.sync_data()?;
        self.end += out.len() as u64;
        self.entries += taken;
        self.last = last;
        Ok(taken)
    }

    /// The first `max` live entries, oldest first, without removing them.
    ///
    /// # Errors
    /// The file cannot be read, or an entry is not `<generation> <line> <text>`.
    pub fn peek(&self, max: usize) -> io::Result<Vec<Line>> {
        let mut reader = BufReader::new(File::open(&self.path)?);
        reader.seek(SeekFrom::Start(self.head))?;
        let mut lines = Vec::new();
        let mut text = String::new();
        while lines.len() < max.min(self.entries) {
            text.clear();
            reader.read_line(&mut text)?;
            lines.push(decode(&text)?);
        }
        Ok(lines)
    }

    /// Removes the first `count` live entries (ingest accepted them) and stores the new head. Clears full when
    /// the buffer is under its capacity again.
    ///
    /// # Errors
    /// The file cannot be read or the head cannot be stored; `count` is more than the live entries.
    pub fn ack(&mut self, count: usize) -> io::Result<()> {
        if count > self.entries {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("ack of {count} entries, {} live", self.entries),
            ));
        }
        if count == 0 {
            return Ok(());
        }
        let mut reader = BufReader::new(File::open(&self.path)?);
        reader.seek(SeekFrom::Start(self.head))?;
        let mut skipped = 0u64;
        let mut text = String::new();
        for _ in 0..count {
            text.clear();
            skipped += reader.read_line(&mut text)? as u64;
        }
        let entry = decode(&text)?;
        self.acked = Position {
            generation: entry.generation,
            line: entry.line,
        };
        self.head += skipped;
        self.entries -= count;
        if self.entries == 0 {
            // Empty: start the file again from 0.
            self.file.set_len(0)?;
            self.head = 0;
            self.end = 0;
        }
        self.store_head()?;
        self.full = false;
        Ok(())
    }

    /// A line was refused for room: the caller stops reading the event file until an [`Buffer::ack`].
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.full
    }

    /// No live entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// The count of live entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
    }

    /// The bytes of the live entries.
    #[must_use]
    pub fn live_bytes(&self) -> u64 {
        self.end - self.head
    }

    /// Rewrites the live entries to the start of a new file, so the file's length is the live bytes again.
    fn compact(&mut self) -> io::Result<()> {
        let tmp = with_suffix(&self.path, ".compact");
        {
            let mut src = File::open(&self.path)?;
            src.seek(SeekFrom::Start(self.head))?;
            let mut dst = File::create(&tmp)?;
            io::copy(&mut io::Read::take(&mut src, self.live_bytes()), &mut dst)?;
            dst.sync_all()?;
        }
        // The head holds an id, not an offset, so it is right for the old file and the new one alike.
        fs::rename(&tmp, &self.path)?;
        self.file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&self.path)?;
        self.end -= self.head;
        self.head = 0;
        Ok(())
    }

    /// The id of the last entry accepted (`0:0` before any).
    #[must_use]
    pub fn acked(&self) -> Position {
        self.acked
    }

    /// The id of the last entry pushed (the acked id when nothing is live): reading resumes after it.
    #[must_use]
    pub fn last(&self) -> Position {
        self.last
    }

    fn store_head(&self) -> io::Result<()> {
        let path = head_path(&self.path);
        let tmp = with_suffix(&path, ".tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(format!("{} {}", self.acked.generation, self.acked.line).as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &path)
    }
}

fn head_path(path: &Path) -> PathBuf {
    with_suffix(path, ".head")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn parse_position(s: &str) -> Option<Position> {
    let (generation, line) = s.split_once(' ')?;
    Some(Position {
        generation: generation.parse().ok()?,
        line: line.parse().ok()?,
    })
}

fn encode(line: &Line) -> String {
    let Line {
        generation,
        line,
        text,
        lost_before,
    } = line;
    if *lost_before == 0 {
        format!("{generation} {line} {text}\n")
    } else {
        format!("{generation}+{lost_before} {line} {text}\n")
    }
}

fn decode(entry: &str) -> io::Result<Line> {
    let entry = entry
        .strip_suffix('\n')
        .ok_or_else(|| invalid("a buffer entry has no end of line"))?;
    let mut parts = entry.splitn(3, ' ');
    let bad = || invalid("a buffer entry does not start with its generation and line");
    let first = parts.next().ok_or_else(bad)?;
    let (generation, lost) = first.split_once('+').unwrap_or((first, "0"));
    let generation = generation.parse().map_err(|_| bad())?;
    let lost_before = lost.parse().map_err(|_| bad())?;
    let line = parts.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
    let text = parts
        .next()
        .ok_or_else(|| invalid("a buffer entry has no text"))?
        .to_owned();
    Ok(Line {
        generation,
        line,
        text,
        lost_before,
    })
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}
