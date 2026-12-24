// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `StorageBackend` suite: what every backend, open or closed, does with listing, delete and copy, and the
//! caller binding of isolation test 11.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use krishiv_platform_ext::storage::{
    AccessMode, Caller, CopyRequest, KeyCut, KeyGrant, KeyRecorder, KeyRequest, Prefix,
    RecordError, StorageBackend, StorageError, VendedKey,
};

use crate::{Error, ensure};

/// Puts objects under the backend's root behind its back (the suite's set-up).
pub trait Fixture: Sync {
    /// Writes `body` at `key` (a key under the root), replacing what is there.
    fn put(&self, key: &str, body: &[u8]) -> impl Future<Output = Result<(), Error>> + Send;
}

fn folder(path: &str) -> Result<Prefix, Error> {
    Ok(Prefix::folder(path)?)
}

fn key(path: &str) -> Result<Prefix, Error> {
    Ok(Prefix::key(path)?)
}

async fn keys<B: StorageBackend>(
    backend: &B,
    prefix: &Prefix,
) -> Result<Vec<(String, u64)>, Error> {
    Ok(backend
        .list(prefix)
        .await?
        .into_iter()
        .map(|e| (e.key, e.size))
        .collect())
}

/// Listing, delete and copy on an empty root: a folder lists every object under it in key order and nothing of
/// a folder that merely shares its name's start; an exact key lists only itself; delete takes a missing key as
/// done; copy never replaces a target; both refuse a folder where a key is meant.
///
/// # Errors
/// The first check that does not hold.
pub async fn list_delete_copy<B: StorageBackend, F: Fixture>(
    backend: &B,
    fixture: &F,
) -> Result<(), Error> {
    for (k, body) in [
        ("t/a", &b"abc"[..]),
        ("t/b/c", b"de"),
        ("tt/z", b"z"),
        ("other/x", b"x"),
    ] {
        fixture.put(k, body).await?;
    }
    let t = folder("t")?;
    let listed = keys(backend, &t).await?;
    ensure(
        listed == [("t/a".to_owned(), 3), ("t/b/c".to_owned(), 2)],
        format!("list t/: {listed:?}"),
    )?;
    let exact = keys(backend, &key("t/a")?).await?;
    ensure(
        exact == [("t/a".to_owned(), 3)],
        format!("list t/a: {exact:?}"),
    )?;
    ensure(
        keys(backend, &key("t/nothing")?).await?.is_empty(),
        "a missing key lists nothing",
    )?;
    ensure(
        keys(backend, &folder("nothing")?).await?.is_empty(),
        "a missing folder lists nothing",
    )?;

    backend.copy(&key("t/a")?, &key("t/copy")?).await?;
    let copied = keys(backend, &key("t/copy")?).await?;
    ensure(
        copied == [("t/copy".to_owned(), 3)],
        format!("copy: {copied:?}"),
    )?;
    let again = backend.copy(&key("t/b/c")?, &key("t/copy")?).await;
    ensure(
        matches!(again, Err(StorageError::AlreadyExists { .. })),
        format!("a copy onto an existing key: {again:?}"),
    )?;
    let kept = keys(backend, &key("t/copy")?).await?;
    ensure(
        kept == [("t/copy".to_owned(), 3)],
        format!("the target was replaced: {kept:?}"),
    )?;

    backend.delete(&key("t/a")?).await?;
    backend.delete(&key("t/a")?).await?;
    // A missing source is its own answer.
    let gone = backend.copy(&key("t/a")?, &key("t/y")?).await;
    ensure(
        matches!(&gone, Err(StorageError::SourceGone { key }) if key == "t/a"),
        format!("a copy of a missing key: {gone:?}"),
    )?;
    let left = keys(backend, &t).await?;
    ensure(
        left == [("t/b/c".to_owned(), 2), ("t/copy".to_owned(), 3)],
        format!("after delete: {left:?}"),
    )?;
    let delete_folder = backend.delete(&t).await;
    ensure(
        matches!(delete_folder, Err(StorageError::WrongShape { .. })),
        format!("delete of a folder: {delete_folder:?}"),
    )?;
    let copy_folder = backend.copy(&t, &key("t/x")?).await;
    ensure(
        matches!(copy_folder, Err(StorageError::WrongShape { .. })),
        format!("copy of a folder: {copy_folder:?}"),
    )?;
    let copy_to_folder = backend.copy(&key("t/copy")?, &folder("u")?).await;
    ensure(
        matches!(copy_to_folder, Err(StorageError::WrongShape { .. })),
        format!("copy onto a folder: {copy_to_folder:?}"),
    )?;
    Ok(())
}

/// One whole object: read whole within its bound, the empty one too; a missing key and one over the bound are
/// told apart; a `commit` write makes a new object under `metadata/` only, and never replaces one.
///
/// # Errors
/// The first check that does not hold.
pub async fn read_and_put_new<B: StorageBackend, F: Fixture>(
    backend: &B,
    fixture: &F,
) -> Result<(), Error> {
    const TABLE: &str = "o/o1/w/w1/t/t9";
    fixture.put("r/a", b"abc").await?;
    fixture.put("r/empty", b"").await?;
    for max in [3, 4, u64::MAX] {
        let got = backend.read(&key("r/a")?, max).await?;
        ensure(got == b"abc", format!("read within {max}: {got:?}"))?;
    }
    for max in [0, 2] {
        let over = backend.read(&key("r/a")?, max).await;
        ensure(
            matches!(&over, Err(StorageError::TooLargeToRead { max: m, .. }) if *m == max),
            format!("read past {max}: {over:?}"),
        )?;
    }
    for max in [0, 5] {
        let empty = backend.read(&key("r/empty")?, max).await?;
        ensure(empty.is_empty(), format!("an empty object: {empty:?}"))?;
    }
    let etag = backend.stat(&key("r/a")?).await?.map(|s| s.etag);
    let etag = etag.ok_or("r/a has no stat")?;
    for (offset, len, want) in [
        (0, 3, &b"abc"[..]),
        (1, 1, b"b"),
        (1, 2, b"bc"),
        (7, 0, b""),
    ] {
        let got = backend.read_range(&key("r/a")?, &etag, offset, len).await?;
        ensure(got == want, format!("{len} bytes from {offset}: {got:?}"))?;
    }
    for (offset, len) in [(0, 4), (2, 2), (3, 1), (9, 1)] {
        let short = backend.read_range(&key("r/a")?, &etag, offset, len).await;
        ensure(
            matches!(short, Err(StorageError::BadResponse { .. })),
            format!("{len} bytes from {offset} of 3: {short:?}"),
        )?;
    }
    for missing in ["r/b", "r"] {
        let gone = backend.read_range(&key(missing)?, &etag, 0, 1).await;
        ensure(
            matches!(&gone, Err(StorageError::NotFound { key }) if key == missing),
            format!("a range of a missing key: {gone:?}"),
        )?;
    }
    // Under an object and at a folder's name there is no object either.
    for missing in ["r/b", "nothing/b", "r/a/b", "r"] {
        let gone = backend.read(&key(missing)?, 5).await;
        ensure(
            matches!(&gone, Err(StorageError::NotFound { key }) if key == missing),
            format!("read of a missing key: {gone:?}"),
        )?;
    }
    let shape = backend.read(&folder("r")?, 5).await;
    ensure(
        matches!(shape, Err(StorageError::WrongShape { .. })),
        format!("read of a folder: {shape:?}"),
    )?;

    let commit = request(AccessMode::Commit, Caller::CommitPath, TABLE)?;
    let file = key(&format!("{TABLE}/metadata/1.metadata.json"))?;
    backend.put_new(&commit, &file, b"one".to_vec()).await?;
    let again = backend.put_new(&commit, &file, b"two!".to_vec()).await;
    ensure(
        matches!(again, Err(StorageError::AlreadyExists { .. })),
        format!("a second write of one key: {again:?}"),
    )?;
    let kept = backend.read(&file, 100).await?;
    ensure(kept == b"one", format!("the object was replaced: {kept:?}"))?;
    for outside in [
        format!("{TABLE}/data/f"),
        format!("{TABLE}x/metadata/f"),
        format!("{TABLE}/metadatax/f"),
        format!("{TABLE}/metadata"),
    ] {
        let got = backend.put_new(&commit, &key(&outside)?, vec![1]).await;
        ensure(
            matches!(got, Err(StorageError::OutsideKey { .. })),
            format!("a write outside metadata/, {outside}: {got:?}"),
        )?;
    }
    let to_folder = backend
        .put_new(&commit, &folder(&format!("{TABLE}/metadata/d"))?, vec![1])
        .await;
    ensure(
        matches!(to_folder, Err(StorageError::WrongShape { .. })),
        format!("a write of a folder: {to_folder:?}"),
    )?;
    for (mode, caller) in [
        (AccessMode::Write, Caller::Client),
        (AccessMode::Commit, Caller::Client),
    ] {
        let next = key(&format!("{TABLE}/metadata/2.metadata.json"))?;
        let got = backend
            .put_new(&request(mode, caller, TABLE)?, &next, vec![1])
            .await;
        ensure(
            matches!(got, Err(StorageError::ModeRefused { .. })),
            format!("a write as {mode:?} from {caller:?}: {got:?}"),
        )?;
    }
    let left = keys(backend, &folder(&format!("{TABLE}/"))?).await?;
    ensure(
        left == [(file.to_string(), 3)],
        format!("only the one write landed: {left:?}"),
    )
}

/// What is at one exact key: an object's size, `ETag` and, where the store keeps one, its SHA-256; nothing for a
/// missing key, a key only a sibling (`s/a.bak`) or a deeper key (`s/a/b`) starts with, or a folder's name. A
/// copy's `x-amz-meta-*` (the catalog's `krishiv-copy`) comes back from the stat where `keeps_metadata`, and
/// none where the store keeps no metadata (a folder store).
///
/// # Errors
/// The first check that does not hold.
pub async fn stat_exact_key<B: StorageBackend, F: Fixture>(
    backend: &B,
    fixture: &F,
    keeps_metadata: bool,
) -> Result<(), Error> {
    // The base64 SHA-256 of `abc` and of no bytes.
    const ABC: &str = "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
    const EMPTY: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    fixture.put("s/a.bak", b"bak").await?;
    fixture.put("s/b/c", b"deep").await?;
    fixture.put("s/abc", b"abc").await?;
    fixture.put("s/empty", b"").await?;
    for (k, size, sha) in [("s/abc", 3, ABC), ("s/empty", 0, EMPTY)] {
        let got = backend
            .stat(&key(k)?)
            .await?
            .ok_or_else(|| format!("no object at {k}"))?;
        ensure(
            got.size == size && got.etag.len() > 2 && got.etag.starts_with('"'),
            format!("stat of {k}: {got:?}"),
        )?;
        ensure(
            got.checksum_sha256.as_deref().is_none_or(|c| c == sha),
            format!("the SHA-256 of {k}: {got:?}"),
        )?;
        let again = backend.stat(&key(k)?).await?;
        ensure(
            again.as_ref() == Some(&got),
            format!("a second stat of {k} differs: {again:?}"),
        )?;
    }
    let marked = vec![("krishiv-copy".to_owned(), "bWFyaw==".to_owned())];
    backend
        .copy_with(&CopyRequest {
            metadata: marked.clone(),
            ..CopyRequest::new(key("s/abc")?, key("s/marked")?)
        })
        .await?;
    let got = backend
        .stat(&key("s/marked")?)
        .await?
        .ok_or("no object at s/marked")?;
    let want = if keeps_metadata { marked } else { Vec::new() };
    ensure(
        got.size == 3 && got.metadata == want,
        format!("stat of a copy with metadata: {got:?}"),
    )?;
    let plain = backend
        .stat(&key("s/abc")?)
        .await?
        .ok_or("no object at s/abc")?;
    ensure(
        plain.metadata.is_empty(),
        format!("an object written with no metadata: {plain:?}"),
    )?;
    for missing in ["s/a", "s/b", "s/abc/d", "s", "nothing/x"] {
        let got = backend.stat(&key(missing)?).await?;
        ensure(got.is_none(), format!("stat of {missing}: {got:?}"))?;
    }
    let shape = backend.stat(&folder("s")?).await;
    ensure(
        matches!(shape, Err(StorageError::WrongShape { .. })),
        format!("stat of a folder: {shape:?}"),
    )
}

/// A key request for `mode` from `caller` on the folder `prefix`.
///
/// # Errors
/// When `prefix` is not a normalised path.
pub fn request(mode: AccessMode, caller: Caller, prefix: &str) -> Result<KeyRequest, Error> {
    Ok(KeyRequest {
        org_id: "o1".to_owned(),
        workspace_id: "w1".to_owned(),
        principal_id: "usr_0123456789abcdefghijklmnop".to_owned(),
        object_id: "tbl_abcdefghijklmnopqrstuvwxyz".to_owned(),
        prefix: Prefix::folder(prefix)?,
        mode,
        caller,
        member_id: None,
        support_id: "support-1".to_owned(),
    })
}

/// Isolation test 11: every mode a caller may not ask for is refused with `ModeRefused` before anything else, and
/// no mode a caller may ask for is refused that way.
///
/// # Errors
/// The first (mode, caller) pair the backend gets wrong.
pub async fn caller_binding<B: StorageBackend>(backend: &B, prefix: &str) -> Result<(), Error> {
    for mode in AccessMode::ALL {
        for caller in Caller::ALL {
            let got = backend.cut_key(&request(mode, caller, prefix)?).await;
            let refused = matches!(got, Err(StorageError::ModeRefused { .. }));
            ensure(
                refused != mode.allowed_from(caller),
                format!("{mode:?} from {caller:?}: {got:?}"),
            )?;
        }
    }
    Ok(())
}

/// A write handle's request for its one staging key: mode `write`, the key itself as the prefix.
///
/// # Errors
/// A key that does not parse.
pub fn staging_request(mode: AccessMode, staging_key: &str) -> Result<KeyRequest, Error> {
    Ok(KeyRequest {
        prefix: key(staging_key)?,
        ..request(mode, Caller::Client, "o/o1/w/w1/v/v1")?
    })
}

/// Uploads in parts onto a staging key: two parts (the first 5 MiB, S3's least for any but the last) completed
/// into one object whose size and bytes are the parts'; a second upload onto that key is refused at its
/// completion (create-only); an aborted upload takes no part and aborts again; a completion naming a part's
/// checksum wrongly writes nothing; and only mode `write` on one exact staging key, the request's own, is taken.
/// `s3`: the store gives the composite SHA-256 (`-<parts>`), else the whole object's.
///
/// # Errors
/// The first check that does not hold.
#[expect(clippy::too_many_lines, reason = "one upload's life, in order")]
pub async fn uploads<B: StorageBackend>(backend: &B, s3: bool) -> Result<(), Error> {
    const STAGING: &str = "o/o1/w/w1/v/v1/.staging/h1";
    let staging = key(STAGING)?;
    let write = staging_request(AccessMode::Write, STAGING)?;
    let first = vec![b'a'; 5 * 1024 * 1024];
    let id = backend.start_upload(&write, &staging).await?;
    // The second part goes first: the order of sending is free, the completion's is rising.
    let two = backend
        .put_part(&write, &staging, &id, 2, b"tail".to_vec())
        .await?;
    let one = backend
        .put_part(&write, &staging, &id, 1, first.clone())
        .await?;
    ensure(
        one.number == 1 && one.etag.starts_with('"') && one.checksum_sha256.len() == 44,
        format!("a part: {one:?}"),
    )?;
    let listed = backend.list_parts(&write, &staging, &id).await?;
    let same = listed.iter().zip([&one, &two]).all(|(got, sent)| {
        got.number == sent.number
            && got.etag == sent.etag
            && got.checksum_sha256.as_ref() == Some(&sent.checksum_sha256)
    });
    let sizes: Vec<u64> = listed.iter().map(|p| p.size).collect();
    ensure(
        same && sizes == [5 * 1024 * 1024, 4],
        format!("the parts listed: {listed:?}"),
    )?;
    let backwards = backend
        .complete_upload(&write, &staging, &id, &[two.clone(), one.clone()])
        .await;
    ensure(
        matches!(backwards, Err(StorageError::WrongShape { .. })),
        format!("parts out of order: {backwards:?}"),
    )?;
    ensure(
        backend.stat(&staging).await?.is_none(),
        "nothing before the completion",
    )?;
    backend
        .complete_upload(&write, &staging, &id, &[one, two])
        .await?;
    let stat = backend
        .stat(&staging)
        .await?
        .ok_or("no object after the completion")?;
    let size = u64::try_from(first.len() + 4)?;
    let sha = stat.checksum_sha256.clone().unwrap_or_default();
    ensure(
        stat.size == size && sha.ends_with("-2") == s3 && !sha.is_empty(),
        format!("the completed object: {stat:?}"),
    )?;
    let bytes = backend.read(&staging, size).await?;
    ensure(
        bytes.len() == first.len() + 4 && bytes.ends_with(b"atail"),
        "the object is the parts in order",
    )?;
    let gone = backend.list_parts(&write, &staging, &id).await;
    ensure(
        matches!(&gone, Err(StorageError::Refused { status: 404, code, .. }) if code == "NoSuchUpload"),
        format!("the parts of a completed upload: {gone:?}"),
    )?;

    // Create-only: a second upload onto the key is refused when it completes, and the first object stays.
    let again = backend.start_upload(&write, &staging).await?;
    let part = backend
        .put_part(&write, &staging, &again, 1, b"other".to_vec())
        .await?;
    let refused = backend
        .complete_upload(&write, &staging, &again, &[part])
        .await;
    ensure(
        matches!(refused, Err(StorageError::AlreadyExists { .. })),
        format!("a second completion onto the key: {refused:?}"),
    )?;
    ensure(
        backend.stat(&staging).await?.map(|s| s.size) == Some(size),
        "the first object stays",
    )?;
    backend.abort_upload(&write, &staging, &again).await?;

    // Aborted: no part is taken, and a second abort is done all the same.
    let other = key("o/o1/w/w1/v/v1/.staging/h2")?;
    let write2 = staging_request(AccessMode::Write, other.as_str())?;
    let id = backend.start_upload(&write2, &other).await?;
    let mut part = backend
        .put_part(&write2, &other, &id, 1, b"x".to_vec())
        .await?;
    // A part named with another part's checksum is not that part.
    part.checksum_sha256 = sha_of_empty();
    let wrong = backend.complete_upload(&write2, &other, &id, &[part]).await;
    ensure(
        matches!(&wrong, Err(e) if !e.write_is_unknown()) && backend.stat(&other).await?.is_none(),
        format!("a wrong part checksum: {wrong:?}"),
    )?;
    backend.abort_upload(&write2, &other, &id).await?;
    let late = backend
        .put_part(&write2, &other, &id, 1, b"x".to_vec())
        .await;
    ensure(
        matches!(&late, Err(StorageError::Refused { status: 404, code, .. }) if code == "NoSuchUpload"),
        format!("a part after the abort: {late:?}"),
    )?;
    backend.abort_upload(&write2, &other, &id).await?;

    // Only `write`, on one exact staging key that is the request's own.
    let read = staging_request(AccessMode::Read, STAGING)?;
    let mode = backend.start_upload(&read, &staging).await;
    ensure(
        matches!(mode, Err(StorageError::ModeRefused { .. })),
        format!("an upload in mode read: {mode:?}"),
    )?;
    for (asked, on) in [
        (STAGING, "o/o1/w/w1/v/v1/f/file"),
        (STAGING, "o/o1/w/w1/v/v1/.staging/h2"),
        ("o/o1/w/w1/v/v1/f/file", "o/o1/w/w1/v/v1/f/file"),
    ] {
        let got = backend
            .start_upload(&staging_request(AccessMode::Write, asked)?, &key(on)?)
            .await;
        ensure(
            matches!(got, Err(StorageError::WrongShape { .. })),
            format!("an upload onto {on} with a key for {asked}: {got:?}"),
        )?;
    }
    Ok(())
}

/// The base64 SHA-256 of no bytes.
fn sha_of_empty() -> String {
    "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=".to_owned()
}

/// The recorder [`records_every_key`] gives a backend: it keeps each record, or refuses it.
#[derive(Debug, Default)]
pub struct Kept {
    cuts: Mutex<Vec<KeyCut>>,
    refuses: AtomicBool,
}

impl Kept {
    fn refuse(&self, refuses: bool) {
        self.refuses.store(refuses, Ordering::Relaxed);
    }

    /// The records since the last call.
    fn take(&self) -> Vec<KeyCut> {
        std::mem::take(&mut *self.cuts.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl KeyRecorder for Kept {
    async fn record(&self, cut: KeyCut) -> Result<(), RecordError> {
        if self.refuses.load(Ordering::Relaxed) {
            return Err("refused by the suite".into());
        }
        self.cuts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(cut);
        Ok(())
    }
}

async fn vended<B: StorageBackend>(backend: &B, request: &KeyRequest) -> Result<VendedKey, Error> {
    match backend.cut_key(request).await? {
        KeyGrant::Key(key) => Ok(key),
        KeyGrant::None => Err("the backend cut no key".into()),
    }
}

/// For every backend that cuts keys: a cut and each later hand-out of its key reach the recorder once, before the
/// key is returned; a record that fails gives no key, and leaves none to hand out later. `make` builds the backend
/// over the recorder it is given.
///
/// # Errors
/// The first check that does not hold.
pub async fn records_every_key<B: StorageBackend>(
    make: impl FnOnce(Arc<Kept>) -> Result<B, Error>,
    prefix: &str,
) -> Result<(), Error> {
    let kept = Arc::new(Kept::default());
    let backend = make(Arc::clone(&kept))?;
    let asked = request(AccessMode::Read, Caller::Client, prefix)?;

    let key = vended(&backend, &asked).await?;
    let records = kept.take();
    let [cut] = records.as_slice() else {
        return Err(format!("a cut made {} records", records.len()).into());
    };
    ensure(
        cut.request == asked && cut.handed_again_at.is_none(),
        format!("the cut's record: {cut:?}"),
    )?;
    ensure(
        key.expires_at == Some(cut.expires_at),
        format!("the key's end and its record's: {cut:?}"),
    )?;

    let again = vended(&backend, &asked).await?;
    let records = kept.take();
    let [handed] = records.as_slice() else {
        return Err(format!("a second request made {} records", records.len()).into());
    };
    // A backend without a cache cuts anew, under an id of its own.
    let same_key = again.access_key_id == key.access_key_id;
    ensure(
        same_key == (handed.key_id == cut.key_id) && same_key == handed.handed_again_at.is_some(),
        format!("the second request's record: {handed:?}"),
    )?;

    let other = request(
        AccessMode::Read,
        Caller::Client,
        &format!("{prefix}/unrecorded"),
    )?;
    kept.refuse(true);
    for (what, request) in [("a cut", &other), ("a hand-out", &asked)] {
        let got = backend.cut_key(request).await.map(|_| "a key");
        ensure(
            matches!(got, Err(StorageError::NotRecorded { .. })),
            format!("{what} without its record: {got:?}"),
        )?;
    }
    kept.refuse(false);
    vended(&backend, &other).await?;
    let records = kept.take();
    ensure(
        matches!(records.as_slice(), [cut] if cut.handed_again_at.is_none()),
        format!("a key without a record was kept: {records:?}"),
    )
}
