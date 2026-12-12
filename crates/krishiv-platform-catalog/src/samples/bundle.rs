// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The image's sample bundle on disk (AO1-5, I6: no network): [`DirBundle`] is [`SampleData`] over
//! `<dir>/<table>/*.parquet`, one folder per table of [`tpch::TABLES`]. It is read once, at open: each file's size
//! from the file system and its row count from its own Parquet footer (`FileMetaData.num_rows`, read by the small
//! Thrift compact reader below), so there is no side list of counts to trust or keep in step. A copy reads the file
//! and hands it whole to the store's create-only write ([`ObjectWrites`]); the largest file at scale 0.1 is
//! `lineitem`'s, about 20 MB.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::iceberg::commit::route::WriteFuture;
use crate::samples::install::{BundleFile, CopyFuture, SampleData};
use crate::samples::tpch;

/// The Parquet magic, at the start and the end of a file.
const MAGIC: &[u8; 4] = b"PAR1";
/// The largest footer read, in bytes: the bundle's are a few kilobytes.
const MAX_FOOTER: u64 = 1 << 20;
/// The deepest nesting the footer reader follows.
const MAX_DEPTH: usize = 32;

/// The managed store's create-only write of one whole object at an absolute address; `platformd` implements it.
pub trait ObjectWrites: Send + Sync {
    /// Writes `bytes` at `path`; an address that already holds an object is refused.
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a>;
}

/// The bundle in a folder, read at [`DirBundle::open`].
pub struct DirBundle {
    dir: PathBuf,
    tables: BTreeMap<&'static str, Vec<BundleFile>>,
    writes: Arc<dyn ObjectWrites>,
}

impl std::fmt::Debug for DirBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirBundle")
            .field("dir", &self.dir)
            .field("tables", &self.tables)
            .finish_non_exhaustive()
    }
}

impl DirBundle {
    /// Reads the bundle under `dir`: every table of [`tpch::TABLES`] needs a folder with at least one `.parquet`
    /// file, each with a readable footer. Answers what is wrong otherwise, so `platformd` stops at start rather
    /// than at a person's click.
    ///
    /// # Errors
    /// A table folder missing or empty, a file not readable, or a footer that is not Parquet's.
    pub fn open(dir: impl Into<PathBuf>, writes: Arc<dyn ObjectWrites>) -> Result<Self, String> {
        let dir = dir.into();
        let mut tables = BTreeMap::new();
        for table in tpch::TABLES {
            let folder = dir.join(table.name);
            let files = table_files(&folder)?;
            if files.is_empty() {
                return Err(format!(
                    "the sample bundle has no .parquet file in `{}`",
                    folder.display()
                ));
            }
            tables.insert(table.name, files);
        }
        Ok(Self {
            dir,
            tables,
            writes,
        })
    }
}

impl SampleData for DirBundle {
    fn files(&self, table: &str) -> Vec<BundleFile> {
        self.tables.get(table).cloned().unwrap_or_default()
    }

    fn copy<'a>(&'a self, table: &'a str, name: &'a str, to: &'a str) -> CopyFuture<'a> {
        Box::pin(async move {
            // Only a name the bundle listed: nothing else under the folder is ever read.
            let listed = self
                .tables
                .get(table)
                .and_then(|files| files.iter().find(|f| f.name == name));
            let Some(listed) = listed else {
                return Err(format!("the sample bundle has no `{table}/{name}`"));
            };
            let size = listed.size;
            let path = self.dir.join(table).join(name);
            let shown = path.display().to_string();
            let bytes = tokio::task::spawn_blocking(move || fs::read(&path))
                .await
                .map_err(|e| format!("the read of `{shown}` stopped: {e}"))?
                .map_err(|e| format!("`{shown}` is not readable: {e}"))?;
            // The manifest states the size read at open; a file changed since would make it wrong.
            if u64::try_from(bytes.len()).ok() != Some(size) {
                return Err(format!(
                    "`{shown}` is {} bytes, not the {size} listed at open",
                    bytes.len()
                ));
            }
            self.writes
                .put_new(to, bytes)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// The `.parquet` files of one table folder, by name.
fn table_files(folder: &Path) -> Result<Vec<BundleFile>, String> {
    let shown = folder.display();
    let entries = fs::read_dir(folder).map_err(|e| format!("`{shown}` is not readable: {e}"))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("`{shown}` is not readable: {e}"))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.ends_with(".parquet") || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| format!("`{}` is not readable: {e}", path.display()))?;
        if !kind.is_file() {
            continue;
        }
        let (size, rows) = parquet_rows(&path)?;
        files.push(BundleFile { name, size, rows });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// A Parquet file's size and `num_rows`, from its footer.
fn parquet_rows(path: &Path) -> Result<(u64, u64), String> {
    let shown = path.display();
    let unreadable = |e: std::io::Error| format!("`{shown}` is not readable: {e}");
    let mut file = File::open(path).map_err(unreadable)?;
    let size = file.metadata().map_err(unreadable)?.len();
    if size < 12 {
        return Err(format!("`{shown}` is too short for Parquet"));
    }
    let mut head = [0_u8; 4];
    file.read_exact(&mut head).map_err(unreadable)?;
    if &head != MAGIC {
        return Err(format!("`{shown}` does not start with Parquet's magic"));
    }
    let mut tail = [0_u8; 8];
    file.seek(SeekFrom::Start(size - 8)).map_err(unreadable)?;
    file.read_exact(&mut tail).map_err(unreadable)?;
    if &tail[4..] != MAGIC {
        return Err(format!("`{shown}` does not end in Parquet's magic"));
    }
    let footer = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    if footer > MAX_FOOTER || footer > size - 12 {
        return Err(format!("`{shown}` names a footer of {footer} bytes"));
    }
    let mut bytes = vec![0_u8; usize::try_from(footer).map_err(|e| e.to_string())?];
    file.seek(SeekFrom::Start(size - 8 - footer))
        .map_err(unreadable)?;
    file.read_exact(&mut bytes).map_err(unreadable)?;
    let rows = num_rows(&bytes).map_err(|e| format!("`{shown}`'s footer: {e}"))?;
    Ok((size, rows))
}

/// `FileMetaData.num_rows` (field 3, `i64`) of a Thrift compact footer.
///
/// # Errors
/// The bytes end early, nest too deep, hold an unknown type, or lack a non-negative field 3.
pub fn num_rows(footer: &[u8]) -> Result<u64, String> {
    let mut reader = Compact {
        bytes: footer,
        at: 0,
    };
    let mut last = 0_i16;
    loop {
        let Some((id, kind)) = reader.field(&mut last)? else {
            return Err("no num_rows".to_owned());
        };
        if id == 3 {
            if kind != I64 {
                return Err(format!("num_rows has type {kind}"));
            }
            let rows = reader.zigzag()?;
            return u64::try_from(rows).map_err(|_| format!("num_rows is {rows}"));
        }
        reader.skip(kind, 0)?;
    }
}

const BOOL_TRUE: u8 = 1;
const BOOL_FALSE: u8 = 2;
const BYTE: u8 = 3;
const I16: u8 = 4;
const I32: u8 = 5;
const I64: u8 = 6;
const DOUBLE: u8 = 7;
const BINARY: u8 = 8;
const LIST: u8 = 9;
const SET: u8 = 10;
const MAP: u8 = 11;
const STRUCT: u8 = 12;

/// A reader of the Thrift compact protocol, enough to skip what it does not need.
struct Compact<'b> {
    bytes: &'b [u8],
    at: usize,
}

impl Compact<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.bytes.get(self.at).ok_or("the footer ends early")?;
        self.at += 1;
        Ok(b)
    }

    fn advance(&mut self, n: u64) -> Result<(), String> {
        let n = usize::try_from(n).map_err(|e| e.to_string())?;
        let end = self.at.checked_add(n).ok_or("the footer ends early")?;
        if end > self.bytes.len() {
            return Err("the footer ends early".to_owned());
        }
        self.at = end;
        Ok(())
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            value |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("a varint is longer than 10 bytes".to_owned())
    }

    fn zigzag(&mut self) -> Result<i64, String> {
        let v = self.varint()?;
        #[expect(
            clippy::cast_possible_wrap,
            reason = "zigzag decoding reinterprets the bits"
        )]
        let half = (v >> 1) as i64;
        Ok(half ^ -((v & 1).cast_signed()))
    }

    /// The next field's id and type; `None` at the struct's stop.
    fn field(&mut self, last: &mut i16) -> Result<Option<(i16, u8)>, String> {
        let header = self.byte()?;
        if header == 0 {
            return Ok(None);
        }
        let kind = header & 0x0f;
        let delta = header >> 4;
        let id = if delta == 0 {
            i16::try_from(self.zigzag()?).map_err(|e| e.to_string())?
        } else {
            last.checked_add(i16::from(delta))
                .ok_or("a field id overflows")?
        };
        *last = id;
        Ok(Some((id, kind)))
    }

    fn skip(&mut self, kind: u8, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("the footer nests too deep".to_owned());
        }
        match kind {
            BOOL_TRUE | BOOL_FALSE => Ok(()),
            BYTE => self.advance(1),
            I16 | I32 | I64 => self.varint().map(drop),
            DOUBLE => self.advance(8),
            BINARY => {
                let n = self.varint()?;
                self.advance(n)
            }
            LIST | SET => {
                let header = self.byte()?;
                let element = header & 0x0f;
                let mut n = u64::from(header >> 4);
                if n == 15 {
                    n = self.varint()?;
                }
                for _ in 0..n {
                    // A list's booleans are one byte each.
                    if element == BOOL_TRUE || element == BOOL_FALSE {
                        self.advance(1)?;
                    } else {
                        self.skip(element, depth + 1)?;
                    }
                }
                Ok(())
            }
            MAP => {
                let n = self.varint()?;
                if n == 0 {
                    return Ok(());
                }
                let kinds = self.byte()?;
                for _ in 0..n {
                    self.skip_element(kinds >> 4, depth + 1)?;
                    self.skip_element(kinds & 0x0f, depth + 1)?;
                }
                Ok(())
            }
            STRUCT => {
                let mut last = 0_i16;
                while let Some((_, inner)) = self.field(&mut last)? {
                    self.skip(inner, depth + 1)?;
                }
                Ok(())
            }
            other => Err(format!("unknown Thrift type {other}")),
        }
    }

    /// A collection's element: a boolean takes one byte there.
    fn skip_element(&mut self, kind: u8, depth: usize) -> Result<(), String> {
        if kind == BOOL_TRUE || kind == BOOL_FALSE {
            self.advance(1)
        } else {
            self.skip(kind, depth)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(u8::try_from(v & 0x7f).unwrap_or(0) | 0x80);
            v >>= 7;
        }
        out.push(u8::try_from(v).unwrap_or(0));
    }

    fn zigzag(v: i64, out: &mut Vec<u8>) {
        varint(((v << 1) ^ (v >> 63)).cast_unsigned(), out);
    }

    /// A `FileMetaData` with version 1, one schema element named `t` and `num_rows` `rows`, then a map and a
    /// list of booleans in a field id the reader must skip (long form).
    fn footer(rows: i64) -> Vec<u8> {
        let mut out = vec![0x15]; // field 1, i32
        zigzag(1, &mut out);
        out.push(0x19); // field 2, list
        out.push(0x1c); // one struct
        out.push(0x48); // field 4, binary
        varint(1, &mut out);
        out.push(b't');
        out.push(0x00); // stop
        out.push(0x16); // field 3, i64
        zigzag(rows, &mut out);
        out.push(0x00);
        out
    }

    #[test]
    fn num_rows_reads_field_three() {
        assert_eq!(num_rows(&footer(600_572)), Ok(600_572));
        assert_eq!(num_rows(&footer(0)), Ok(0));
    }

    #[test]
    fn num_rows_skips_fields_before_it() {
        // Field 7 (long form): map<i32, bool> of 2; field 8: list<bool> of 17 (size past the nibble); field 3
        // (long form, a lower id) last.
        let mut out = vec![0x0b];
        zigzag(7, &mut out);
        varint(2, &mut out);
        out.push(0x51);
        out.extend([0x02, 0x01, 0x04, 0x02]);
        out.push(0x19);
        out.push(0xf1);
        varint(17, &mut out);
        out.extend([1_u8; 17]);
        out.push(0x06);
        zigzag(3, &mut out);
        zigzag(5, &mut out);
        out.push(0x00);
        assert_eq!(num_rows(&out), Ok(5));
    }

    #[test]
    fn num_rows_refuses_what_it_cannot_read() {
        assert!(num_rows(&[]).is_err());
        assert!(num_rows(&[0x00]).is_err());
        assert!(num_rows(&footer(-1)).is_err());
        let full = footer(9);
        assert!(num_rows(&full[..full.len() - 3]).is_err());
        assert!(num_rows(&[0x1d]).is_err()); // type 13
        let deep = vec![0x1c; 40]; // field 1, struct, nested 40 deep
        assert!(num_rows(&deep).is_err());
        assert!(
            num_rows(&[
                0x15, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01
            ])
            .is_err()
        );
    }
}
