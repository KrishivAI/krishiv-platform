// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The file in which the worker keeps its [`KeepRecord`], in a folder of its own that `serve` cannot write.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use krishiv_platform_backup::KeepRecord;
use serde::{Deserialize, Serialize};

use crate::log_text::log_error;

/// The file's name in the worker's folder.
const NAME: &str = "keep.json";
/// The version of the file written here.
const FORMAT: u32 = 1;

#[derive(Deserialize, Serialize)]
struct Written {
    format: u32,
    record: KeepRecord,
}

/// The record and its file. A record that cannot be written still counts for as long as the worker runs.
#[derive(Debug)]
pub(super) struct KeepFile {
    path: PathBuf,
    record: KeepRecord,
    /// The file has another record, or none.
    unsaved: bool,
    /// The log has been told that the file cannot be written.
    told: bool,
}

impl KeepFile {
    /// Reads the file in `folder`. One that is missing or cannot be read is an empty record, which deletes nothing
    /// for seven days.
    pub(super) fn open(folder: &Path) -> Self {
        let path = folder.join(NAME);
        let record = match read(&path) {
            Ok(record) => record,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    log_error("backup.keep_not_read", Some(&path.to_string_lossy()), &e);
                }
                KeepRecord::default()
            }
        };
        Self {
            path,
            record,
            unsaved: false,
            told: false,
        }
    }

    /// Notes that the schedule says `keep` at `now`.
    pub(super) fn observe(&mut self, keep: u32, now: Timestamp) {
        let seen = self.record.seen(keep, now);
        self.unsaved |= seen != self.record;
        self.record = seen;
        if !self.unsaved {
            return;
        }
        match write(&self.path, &self.record) {
            Ok(()) => {
                self.unsaved = false;
                self.told = false;
            }
            Err(e) => {
                if !self.told {
                    log_error(
                        "backup.keep_not_saved",
                        Some(&self.path.to_string_lossy()),
                        &e,
                    );
                }
                self.told = true;
            }
        }
    }

    /// The number backups are deleted by; `None` deletes nothing.
    pub(super) fn in_force(&self) -> Option<u32> {
        self.record.in_force()
    }
}

fn read(path: &Path) -> io::Result<KeepRecord> {
    let written: Written = serde_json::from_slice(&fs::read(path)?)?;
    if written.format != FORMAT {
        return Err(io::Error::other(format!(
            "it has format {}, and this version reads {FORMAT}",
            written.format
        )));
    }
    Ok(written.record)
}

/// Writes a new file and puts it in the old one's place, so that a stop in between leaves one of the two whole.
fn write(path: &Path, record: &KeepRecord) -> io::Result<()> {
    let text = serde_json::to_vec(&Written {
        format: FORMAT,
        record: record.clone(),
    })?;
    let new = path.with_extension("new");
    let mut file = File::create(&new)?;
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    // The new name outlives a power cut only once the folder is on the disk too.
    match path.parent() {
        Some(folder) => File::open(folder)?.sync_all(),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;

    use super::*;

    fn at(hours: i64) -> Timestamp {
        Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hours)
    }

    #[test]
    fn a_record_outlives_the_worker_and_one_that_cannot_be_read_deletes_nothing() -> io::Result<()>
    {
        let folder = tempfile::tempdir()?;
        let mut file = KeepFile::open(folder.path());
        file.observe(7, at(0));
        assert_eq!(file.in_force(), None);

        let mut file = KeepFile::open(folder.path());
        file.observe(7, at(7 * 24));
        assert_eq!(file.in_force(), Some(7));
        assert_eq!(KeepFile::open(folder.path()).in_force(), Some(7));

        for text in [
            "",
            "{}",
            r#"{"format":2,"record":{"in_force":1,"next":null}}"#,
        ] {
            fs::write(folder.path().join(NAME), text)?;
            assert_eq!(KeepFile::open(folder.path()).in_force(), None, "{text}");
        }
        Ok(())
    }

    #[test]
    fn a_record_that_could_not_be_written_is_written_when_it_can_be() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let later = folder.path().join("later");
        let mut file = KeepFile::open(&later);
        file.observe(7, at(0));
        file.observe(7, at(7 * 24));
        assert_eq!(file.in_force(), Some(7));
        fs::create_dir(&later)?;
        file.observe(7, at(7 * 24 + 1));
        assert_eq!(KeepFile::open(&later).in_force(), Some(7));
        Ok(())
    }
}
