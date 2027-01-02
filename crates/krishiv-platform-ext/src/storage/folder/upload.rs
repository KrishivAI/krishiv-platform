// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The folder store's uploads in parts, the analogue of S3's: upload `<id>` of the staging key
//! `…/.staging/<handle>` keeps its parts as files `1`, `2`, … in `…/.staging/.uploads/<handle>/<id>/` (hidden as
//! all of `.staging/` is); the completion checks each part's `ETag` and SHA-256 against its bytes and writes
//! their concatenation to the key create-only, as [`write_new`] writes any object, then drops the folder. A part
//! sent again replaces the earlier one, as on S3. There is no part URL: a folder has no HTTP endpoint.
//!
//! An upload folder left by a crash between the start and the record of its id on the handle has no abort (the
//! catalog's upload sweep aborts only uploads whose id it holds, and S3's lifecycle rule for incomplete uploads has
//! no folder analogue): the catalog's staging sweep (`krishiv_platform_catalog::volumes::staging`) deletes its
//! parts with the handle's other staging objects, a day after the handle expired. The emptied folders stay.

use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use super::{DIR_FLAGS, Hashed, errno, hash_into, io, open_folder, split, write_new};
use crate::storage::upload::check_parts;
use crate::storage::{Prefix, StorageError, StoredPart, TargetCondition, UploadedPart, checksum};

/// The folder that holds the uploads of `key`: its components under the root.
fn uploads_of(key: &Prefix) -> (Vec<&str>, &str) {
    let (mut parts, name) = split(key);
    parts.push(".uploads");
    parts.push(name);
    (parts, name)
}

/// The components of upload `id`'s folder, once `id` is checked to be one this store made.
fn upload_folder<'a>(key: &'a Prefix, id: &'a str) -> Result<Vec<&'a str>, StorageError> {
    let made_here = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    if !made_here {
        return Err(no_upload("UploadPart", key));
    }
    let (mut parts, _) = uploads_of(key);
    parts.push(id);
    Ok(parts)
}

fn no_upload(operation: &'static str, key: &Prefix) -> StorageError {
    StorageError::Refused {
        operation,
        key: key.to_string(),
        status: 404,
        code: "NoSuchUpload".to_owned(),
    }
}

fn invalid_part(key: &Prefix) -> StorageError {
    StorageError::Refused {
        operation: "CompleteMultipartUpload",
        key: key.to_string(),
        status: 400,
        code: "InvalidPart".to_owned(),
    }
}

/// A new upload id: the process, the time and a counter, digits and `-` only.
fn new_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = jiff::Timestamp::now().as_nanosecond();
    format!("{}-{nanos}-{n}", std::process::id())
}

pub(super) fn start(root: &PathBuf, key: &Prefix) -> Result<String, StorageError> {
    let id = new_id();
    let parts = upload_folder(key, &id)?;
    open_folder(root, &parts, true)
        .map_err(errno(key.as_str()))?
        .ok_or_else(|| no_upload("CreateMultipartUpload", key))?;
    Ok(id)
}

pub(super) fn put_part(
    root: &PathBuf,
    key: &Prefix,
    id: &str,
    number: u16,
    body: &[u8],
) -> Result<UploadedPart, StorageError> {
    check_parts(key, &[number])?;
    let k = key.as_str();
    let dir = open_folder(root, &upload_folder(key, id)?, false)
        .map_err(errno(k))?
        .ok_or_else(|| no_upload("UploadPart", key))?;
    let temp = format!(".part-{}", new_id());
    let file = rustix::fs::openat(
        &dir,
        temp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )
    .map_err(errno(k))?;
    let mut file = File::from(file);
    file.write_all(body)
        .and_then(|()| file.sync_all())
        .map_err(io(k))?;
    rustix::fs::renameat(&dir, temp.as_str(), &dir, number.to_string().as_str())
        .map_err(errno(k))?;
    rustix::fs::fsync(&dir).map_err(errno(k))?;
    let hashed = Hashed {
        digest: Sha256::digest(body).into(),
        size: u64::try_from(body.len()).unwrap_or(u64::MAX),
    };
    Ok(UploadedPart {
        number,
        etag: hashed.etag(),
        checksum_sha256: checksum::base64(&hashed.digest),
    })
}

/// The parts of upload `id`, by rising number, each read whole for its `ETag` and SHA-256.
pub(super) fn list_parts(
    root: &PathBuf,
    key: &Prefix,
    id: &str,
) -> Result<Vec<StoredPart>, StorageError> {
    let k = key.as_str();
    let dir = open_folder(root, &upload_folder(key, id)?, false)
        .map_err(errno(k))?
        .ok_or_else(|| no_upload("ListParts", key))?;
    let mut numbers = Vec::new();
    for entry in rustix::fs::Dir::read_from(&dir).map_err(errno(k))? {
        let entry = entry.map_err(errno(k))?;
        // A part still being written is `.part-…`: no number.
        let number = entry.file_name().to_str().ok().and_then(|n| n.parse().ok());
        numbers.extend(number.filter(|n| check_parts(key, &[*n]).is_ok()));
    }
    numbers.sort_unstable();
    let mut parts = Vec::with_capacity(numbers.len());
    for number in numbers {
        let file = rustix::fs::openat(
            &dir,
            number.to_string().as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno(k))?;
        let hashed = hash_into(&mut File::from(file), &mut std::io::sink()).map_err(io(k))?;
        parts.push(StoredPart {
            number,
            size: hashed.size,
            etag: hashed.etag(),
            checksum_sha256: Some(checksum::base64(&hashed.digest)),
        });
    }
    Ok(parts)
}

pub(super) fn complete(
    root: &PathBuf,
    key: &Prefix,
    id: &str,
    parts: &[UploadedPart],
) -> Result<(), StorageError> {
    let numbers: Vec<u16> = parts.iter().map(|p| p.number).collect();
    check_parts(key, &numbers)?;
    let k = key.as_str();
    let dir = open_folder(root, &upload_folder(key, id)?, false)
        .map_err(errno(k))?
        .ok_or_else(|| no_upload("CompleteMultipartUpload", key))?;
    write_new(root, key, &TargetCondition::Absent, None, |to| {
        for part in parts {
            let file = match rustix::fs::openat(
                &dir,
                part.number.to_string().as_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(Errno::NOENT) => return Err(invalid_part(key)),
                Err(e) => return Err(errno(k)(e)),
            };
            let hashed = hash_into(&mut File::from(file), &mut *to).map_err(io(k))?;
            if hashed.etag() != part.etag
                || checksum::base64(&hashed.digest) != part.checksum_sha256
            {
                return Err(invalid_part(key));
            }
        }
        Ok(())
    })?;
    // Written: the parts are not needed, and a folder left behind is only space.
    let _ = abort(root, key, id);
    Ok(())
}

pub(super) fn abort(root: &PathBuf, key: &Prefix, id: &str) -> Result<(), StorageError> {
    let k = key.as_str();
    let (parent, _) = uploads_of(key);
    let Some(uploads) = open_folder(root, &parent, false).map_err(errno(k))? else {
        return Ok(());
    };
    upload_folder(key, id)?;
    let dir = match rustix::fs::openat(&uploads, id, DIR_FLAGS, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(()),
        Err(e) => return Err(errno(k)(e)),
    };
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(&dir).map_err(errno(k))? {
        let entry = entry.map_err(errno(k))?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(entry.file_name().to_owned());
        }
    }
    for name in names {
        match rustix::fs::unlinkat(&dir, name.as_c_str(), AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(errno(k)(e)),
        }
    }
    match rustix::fs::unlinkat(&uploads, id, AtFlags::REMOVEDIR) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(errno(k)(e)),
    }
}
