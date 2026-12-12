// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What MinIO does.8's one-part multipart copy and.6's start probe: the answers the `minio` dialect and
//! [`CopyGuard`] rest on. A missing MinIO fails these tests (see the `minio` module).

use krishiv_platform_ext::storage::policy::PolicyDialect;
use krishiv_platform_ext::storage::sigv4::Method;
use krishiv_platform_ext::storage::{
    CopyChecksum, CopyGuard, CopyRequest, Prefix, StaticBackend, StorageBackend, StorageError,
    TargetCondition,
};
use krishiv_platform_ext_tests::minio::{Minio, ROOT};
use krishiv_platform_ext_tests::suite::Fixture;
use krishiv_platform_ext_tests::{Error, ensure};

async fn body(minio: &Minio, key_in_root: &str) -> Result<(u16, Vec<u8>), Error> {
    let r = minio
        .send(
            minio.root_key(),
            Method::Get,
            &format!("{ROOT}{key_in_root}"),
            Vec::new(),
            &[],
            &[],
        )
        .await?;
    Ok((r.status, r.body))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The copy keeps the source's bytes and type, takes its metadata from the request and never from the source,
/// and MinIO keeps `If-None-Match: *` on `CompleteMultipartUpload`: with the listing off
/// ([`CopyGuard::Store`]) an existing target is refused by the store and keeps its bytes, and no upload is
/// left behind.
#[tokio::test]
async fn minio_keeps_if_none_match_on_complete_multipart_upload() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let key = minio.root_key().clone();
    let src = format!("{ROOT}c/src");
    let put = minio
        .send(
            &key,
            Method::Put,
            &src,
            b"source bytes".to_vec(),
            &[],
            &[
                ("content-type", "text/plain"),
                ("x-amz-meta-krishiv-copy", "h1"),
            ],
        )
        .await?;
    ensure(put.status == 200, format!("seed: HTTP {}", put.status))?;
    minio.put("c/old", b"old bytes").await?;
    let backend = StaticBackend::new(minio.store()?.with_copy_guard(CopyGuard::Store));

    let copied = backend
        .copy_with(&CopyRequest {
            metadata: vec![("krishiv-copy".to_owned(), "h2".to_owned())],
            ..CopyRequest::new(Prefix::key("c/src")?, Prefix::key("c/new")?)
        })
        .await?;
    let got = minio
        .send(
            &key,
            Method::Head,
            &format!("{ROOT}c/new"),
            Vec::new(),
            &[],
            &[],
        )
        .await?;
    ensure(got.status == 200, format!("head new: HTTP {}", got.status))?;
    ensure(
        header(&got.headers, "content-type") == Some("text/plain"),
        format!("type: {:?}", got.headers),
    )?;
    ensure(
        header(&got.headers, "x-amz-meta-krishiv-copy") == Some("h2"),
        format!("metadata: {:?}", got.headers),
    )?;
    ensure(
        copied.etag.as_deref() == header(&got.headers, "etag"),
        format!("the answered ETag {:?} is the target's", copied.etag),
    )?;
    ensure(
        header(&got.headers, "etag").is_some_and(|e| e.ends_with("-1\"")),
        format!(
            "a one-part multipart ETag: {:?}",
            header(&got.headers, "etag")
        ),
    )?;
    ensure(
        body(&minio, "c/new").await? == (200, b"source bytes".to_vec()),
        "copied bytes",
    )?;

    let r = backend
        .copy(&Prefix::key("c/src")?, &Prefix::key("c/old")?)
        .await;
    ensure(
        matches!(r, Err(StorageError::AlreadyExists { .. })),
        format!("an existing target with the store's condition only: {r:?}"),
    )?;
    ensure(
        body(&minio, "c/old").await? == (200, b"old bytes".to_vec()),
        "the target kept its bytes",
    )?;
    let uploads = minio
        .send(
            &key,
            Method::Get,
            "",
            Vec::new(),
            &[("uploads", ""), ("prefix", ROOT)],
            &[],
        )
        .await?;
    let text = String::from_utf8_lossy(&uploads.body);
    ensure(
        uploads.status == 200 && !text.contains("<Upload>"),
        format!("the refused upload was aborted: {text}"),
    )?;
    Ok(())
}

/// `If-Match` on `CompleteMultipartUpload` (the copy over an existing key): MinIO completes on the target's
/// `ETag` and refuses another with 412.
#[tokio::test]
async fn minio_keeps_if_match_on_complete_multipart_upload() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let key = minio.root_key().clone();
    minio.put("m/src", b"new bytes").await?;
    minio.put("m/dst", b"old bytes").await?;
    let target = format!("{ROOT}m/dst");
    let head = minio
        .send(&key, Method::Head, &target, Vec::new(), &[], &[])
        .await?;
    let etag = header(&head.headers, "etag").ok_or("no ETag")?.to_owned();
    for (if_match, want) in [("\"0123\"", 412_u16), (etag.as_str(), 200)] {
        let created = minio
            .send(
                &key,
                Method::Post,
                &target,
                Vec::new(),
                &[("uploads", "")],
                &[],
            )
            .await?;
        let text = String::from_utf8_lossy(&created.body).into_owned();
        let upload = text
            .split("<UploadId>")
            .nth(1)
            .and_then(|t| t.split("</UploadId>").next())
            .ok_or_else(|| format!("no upload id: {text}"))?
            .to_owned();
        let source = format!("/{}/{ROOT}m/src", minio.bucket());
        let part = minio
            .send(
                &key,
                Method::Put,
                &target,
                Vec::new(),
                &[("partNumber", "1"), ("uploadId", &upload)],
                &[("x-amz-copy-source", &source)],
            )
            .await?;
        let text = String::from_utf8_lossy(&part.body).into_owned();
        let part_etag = text
            .split("<ETag>")
            .nth(1)
            .and_then(|t| t.split("</ETag>").next())
            .ok_or_else(|| format!("no part ETag: {text}"))?
            .to_owned();
        let done = minio
            .send(
                &key,
                Method::Post,
                &target,
                format!(
                    "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{part_etag}</ETag></Part></CompleteMultipartUpload>"
                )
                .into_bytes(),
                &[("uploadId", &upload)],
                &[("if-match", if_match)],
            )
            .await?;
        ensure(
            done.status == want,
            format!(
                "If-Match {if_match}: HTTP {}, want {want}: {}",
                done.status,
                String::from_utf8_lossy(&done.body)
            ),
        )?;
        if want != 200 {
            let _ = minio
                .send(
                    &key,
                    Method::Delete,
                    &target,
                    Vec::new(),
                    &[("uploadId", &upload)],
                    &[],
                )
                .await?;
            ensure(
                body(&minio, "m/dst").await? == (200, b"old bytes".to_vec()),
                "kept on a mismatch",
            )?;
        }
    }
    ensure(
        body(&minio, "m/dst").await? == (200, b"new bytes".to_vec()),
        "replaced on a match",
    )?;
    Ok(())
}

/// : the start probe in the `aws` dialect fails on MinIO naming the `minio` dialect; in the `minio` dialect it
/// passes.
#[tokio::test]
async fn the_start_probe_on_minio_names_the_minio_dialect() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let r = minio.sts_backend_in(PolicyDialect::Aws)?.probe().await;
    let text = r
        .as_ref()
        .map_err(ToString::to_string)
        .err()
        .unwrap_or_default();
    ensure(
        text.contains("krishiv.platform.storage.sts.dialect = minio"),
        format!("the aws dialect on MinIO: {r:?}"),
    )?;
    minio.sts_backend_in(PolicyDialect::Minio)?.probe().await?;
    Ok(())
}

/// Fable review 54b8263, finding 4: a source uploaded with its SHA-256 (as every client upload is). MinIO
/// refuses every part copy into a SHA256 upload, the source's SHA-256 notwithstanding ("checksum
/// missing"), so [`CopyChecksum::Sha256`] fails there and leaves no upload; the default asks for none and
/// copies the bytes.
#[tokio::test]
async fn minio_refuses_a_sha256_part_copy() -> Result<(), Error> {
    const FULL: &str = "A+bMChEOT+cJZ0cqUBZjbxcLdQ98otXTnjtVUiFJ6ok=";
    let minio = Minio::new().await?;
    let key = minio.root_key().clone();
    let put = minio
        .send(
            &key,
            Method::Put,
            &format!("{ROOT}s/src"),
            b"checksum bytes".to_vec(),
            &[],
            &[("x-amz-checksum-sha256", FULL)],
        )
        .await?;
    ensure(put.status == 200, format!("seed: HTTP {}", put.status))?;
    let (src, dst) = (Prefix::key("s/src")?, Prefix::key("s/dst")?);
    let sha = StaticBackend::new(minio.store()?.with_copy_checksum(CopyChecksum::Sha256));
    let r = sha.copy(&src, &dst).await;
    ensure(
        matches!(&r, Err(StorageError::Refused { operation: "UploadPartCopy", status: 400, code, .. }) if code == "InvalidArgument"),
        format!("a SHA256 part copy on MinIO: {r:?}"),
    )?;
    let uploads = minio
        .send(
            &key,
            Method::Get,
            "",
            Vec::new(),
            &[("uploads", ""), ("prefix", ROOT)],
            &[],
        )
        .await?;
    let text = String::from_utf8_lossy(&uploads.body);
    ensure(
        uploads.status == 200 && !text.contains("<Upload>"),
        format!("the refused upload was aborted: {text}"),
    )?;
    StaticBackend::new(minio.store()?).copy(&src, &dst).await?;
    ensure(
        body(&minio, "s/dst").await? == (200, b"checksum bytes".to_vec()),
        "copied bytes",
    )?;
    Ok(())
}

/// 's copy probe at start: a `sha256` store on MinIO fails start naming `copyChecksum = none` and leaves no
/// probe object and no upload; the default store has nothing to probe.
#[tokio::test]
async fn minio_copy_probe_refuses_sha256_and_leaves_nothing() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let sha = StaticBackend::new(minio.store()?.with_copy_checksum(CopyChecksum::Sha256));
    let r = sha.probe_copy_checksum().await;
    ensure(
        matches!(&r, Err(StorageError::CopyProbe { hint, .. }) if hint.contains("krishiv.platform.storage.copyChecksum = none")),
        format!("the copy probe on MinIO: {r:?}"),
    )?;
    let left = StaticBackend::new(minio.store()?)
        .list(&Prefix::folder(".krishiv-probe")?)
        .await?;
    ensure(left.is_empty(), format!("probe objects left: {left:?}"))?;
    let uploads = minio
        .send(
            minio.root_key(),
            Method::Get,
            "",
            Vec::new(),
            &[("uploads", ""), ("prefix", ROOT)],
            &[],
        )
        .await?;
    let text = String::from_utf8_lossy(&uploads.body);
    ensure(
        uploads.status == 200 && !text.contains("<Upload>"),
        format!("the probe's upload was aborted: {text}"),
    )?;
    StaticBackend::new(minio.store()?)
        .probe_copy_checksum()
        .await?;
    Ok(())
}

/// Fable review 54b8263, finding 2: a zero-byte source is not part-copied; the target is an empty object
/// with the source's type, and an existing target is refused.
#[tokio::test]
async fn minio_copies_a_zero_byte_source_as_an_empty_put() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let key = minio.root_key().clone();
    let put = minio
        .send(
            &key,
            Method::Put,
            &format!("{ROOT}z/src"),
            Vec::new(),
            &[],
            &[("content-type", "text/csv")],
        )
        .await?;
    ensure(put.status == 200, format!("seed: HTTP {}", put.status))?;
    minio.put("z/old", b"old bytes").await?;
    let backend = StaticBackend::new(minio.store()?);
    let copied = backend
        .copy(&Prefix::key("z/src")?, &Prefix::key("z/new")?)
        .await?;
    let got = minio
        .send(
            &key,
            Method::Head,
            &format!("{ROOT}z/new"),
            Vec::new(),
            &[],
            &[],
        )
        .await?;
    ensure(got.status == 200, format!("head new: HTTP {}", got.status))?;
    ensure(
        header(&got.headers, "content-type") == Some("text/csv"),
        format!("type: {:?}", got.headers),
    )?;
    ensure(
        header(&got.headers, "content-length") == Some("0"),
        format!("length: {:?}", got.headers),
    )?;
    ensure(
        copied.etag.as_deref() == header(&got.headers, "etag"),
        format!("the answered ETag {:?}", copied.etag),
    )?;
    let r = backend
        .copy(&Prefix::key("z/src")?, &Prefix::key("z/old")?)
        .await;
    ensure(
        matches!(r, Err(StorageError::AlreadyExists { .. })),
        format!("an existing target: {r:?}"),
    )?;
    ensure(
        body(&minio, "z/old").await? == (200, b"old bytes".to_vec()),
        "the target kept its bytes",
    )?;
    Ok(())
}

/// Fable review 558e8ac, item 4: `copy_with` over an existing key on MinIO, by its `ETag`. A matching `ETag`
/// replaces the target, a different one is `TargetChanged` and keeps it, and so is a named target that is gone,
/// for a part copy and for an empty source's put. MinIO answers `If-Match` on a missing key with the status
/// pinned here, which the backend reads as the gone target.
#[tokio::test]
async fn minio_copy_with_an_etag_replaces_only_that_target() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let key = minio.root_key().clone();
    minio.put("e/src", b"new bytes").await?;
    minio.put("e/dst", b"old bytes").await?;
    minio.put("e/empty", b"").await?;
    let head = minio
        .send(
            &key,
            Method::Head,
            &format!("{ROOT}e/dst"),
            Vec::new(),
            &[],
            &[],
        )
        .await?;
    let etag = header(&head.headers, "etag").ok_or("no ETag")?.to_owned();
    // The raw answer: `If-Match` on a key with no object.
    let raw = minio
        .send(
            &key,
            Method::Put,
            &format!("{ROOT}e/none-raw"),
            Vec::new(),
            &[],
            &[("if-match", etag.as_str())],
        )
        .await?;
    ensure(
        raw.status == MINIO_IF_MATCH_MISSING
            && String::from_utf8_lossy(&raw.body).contains("<Code>NoSuchKey</Code>"),
        format!(
            "If-Match on a missing key: HTTP {}: {}",
            raw.status,
            String::from_utf8_lossy(&raw.body)
        ),
    )?;
    let backend = StaticBackend::new(minio.store()?);
    let over = |from: &str, to: &str, etag: &str| -> Result<CopyRequest, Error> {
        Ok(CopyRequest {
            target_condition: TargetCondition::Etag(etag.to_owned()),
            ..CopyRequest::new(Prefix::key(from)?, Prefix::key(to)?)
        })
    };
    let r = backend
        .copy_with(&over("e/src", "e/dst", "\"0123\"")?)
        .await;
    ensure(
        matches!(r, Err(StorageError::TargetChanged { .. })),
        format!("another ETag: {r:?}"),
    )?;
    ensure(
        body(&minio, "e/dst").await? == (200, b"old bytes".to_vec()),
        "kept on a mismatch",
    )?;
    for (from, to) in [("e/src", "e/gone"), ("e/empty", "e/gone")] {
        let r = backend.copy_with(&over(from, to, &etag)?).await;
        ensure(
            matches!(r, Err(StorageError::TargetChanged { .. })),
            format!("{from} over a gone target: {r:?}"),
        )?;
        ensure(body(&minio, to).await?.0 == 404, "nothing written")?;
    }
    let copied = backend.copy_with(&over("e/src", "e/dst", &etag)?).await?;
    ensure(copied.etag.is_some(), "the new ETag is answered")?;
    ensure(
        body(&minio, "e/dst").await? == (200, b"new bytes".to_vec()),
        "replaced on a match",
    )?;
    Ok(())
}

/// MinIO RELEASE.2026-11-09's status for `If-Match` on a key with no object (`NoSuchKey`). AWS answers the same
/// `404 Not Found` (conditional-writes guide: no current version, or a delete marker); `412` is only an `ETag`
/// mismatch.
const MINIO_IF_MATCH_MISSING: u16 = 404;
