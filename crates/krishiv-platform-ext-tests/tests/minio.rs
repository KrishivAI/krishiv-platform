// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The storage isolation tests on a real MinIO (3, 7 and 11), and the `StorageBackend` suite on the `static` and
//! `sts` backends. A missing MinIO fails these tests (see the `minio` module).

use krishiv_platform_ext::storage::sigv4::Method;
use krishiv_platform_ext::storage::{
    AccessMode, Caller, CopyRequest, KeyGrant, Prefix, StorageBackend, StsBackend, VendedKey,
};
use krishiv_platform_ext_tests::http::{TcpTransport, put_to};
use krishiv_platform_ext_tests::minio::{Minio, Unkept};
use krishiv_platform_ext_tests::suite::{
    Fixture, caller_binding, list_delete_copy, read_and_put_new, records_every_key, request,
    staging_request, stat_exact_key, uploads,
};
use krishiv_platform_ext_tests::{Error, ensure};

const T1: &str = "o/o1/w/w1/t/t1";
const T2: &str = "o/o1/w/w1/t/t2";
const T1X: &str = "o/o1/w/w1/t/t1x";
const V1: &str = "o/o1/w/w1/v/v1";

async fn cut(
    backend: &StsBackend<TcpTransport, Unkept>,
    mode: AccessMode,
    caller: Caller,
    prefix: &str,
) -> Result<VendedKey, Error> {
    match backend.cut_key(&request(mode, caller, prefix)?).await? {
        KeyGrant::Key(key) => Ok(key),
        KeyGrant::None => Err("an sts backend gave no key".into()),
    }
}

/// `actual` is `want` for `what`.
fn status(what: &str, actual: u16, want: u16) -> Result<(), Error> {
    ensure(
        actual == want,
        format!("{what}: HTTP {actual}, want {want}"),
    )
}

async fn seed(minio: &Minio) -> Result<(), Error> {
    for prefix in [T1, T2, T1X, V1] {
        minio.put(&format!("{prefix}/data/f"), b"seed").await?;
    }
    Ok(())
}

#[tokio::test]
async fn static_passes_the_suite() -> Result<(), Error> {
    let minio = Minio::new().await?;
    list_delete_copy(&minio.static_backend()?, &minio).await?;
    read_and_put_new(&minio.static_backend()?, &minio).await?;
    stat_exact_key(&minio.static_backend()?, &minio, true).await
}

#[tokio::test]
async fn sts_passes_the_suite() -> Result<(), Error> {
    let minio = Minio::new().await?;
    list_delete_copy(&minio.sts_backend()?, &minio).await?;
    read_and_put_new(&minio.sts_backend()?, &minio).await?;
    stat_exact_key(&minio.sts_backend()?, &minio, true).await
}

#[tokio::test]
async fn uploads_on_both_s3_backends() -> Result<(), Error> {
    // Each on its own root: both write the same staging keys.
    uploads(&Minio::new().await?.static_backend()?, true).await?;
    uploads(&Minio::new().await?.sts_backend()?, true).await
}

/// A part's pre-signed URL, cut by the `sts` backend for one staging key, takes the part whose size and SHA-256 it
/// signs and no other bytes; the part it took completes the upload.
#[tokio::test]
async fn a_part_url_takes_only_the_signed_bytes() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{AccessMode, PartSpec, Prefix, UploadedPart, checksum};
    let minio = Minio::new().await?;
    let backend = minio.sts_backend()?;
    let staging = "o/o1/w/w1/v/v1/.staging/h3";
    let (write, key) = (
        staging_request(AccessMode::Write, staging)?,
        Prefix::key(staging)?,
    );
    let id = backend.start_upload(&write, &key).await?;
    let body = b"part bytes";
    let sha = checksum::full_sha256(body);
    let spec = PartSpec {
        number: 1,
        size: 10,
        checksum_sha256: sha.clone(),
    };
    let url = backend.part_url(&write, &key, &id, &spec, 300).await?;
    ensure(
        url.headers
            .contains(&("content-length".to_owned(), "10".to_owned())),
        format!("the URL's headers carry the part's size: {:?}", url.headers),
    )?;
    ensure(
        !format!("{url:?}").contains("Signature"),
        "the URL stays out of Debug",
    )?;
    let (other, _) = put_to(&url, b"PART BYTES").await?;
    ensure(
        other == 400,
        format!("other bytes of its size on the URL: {other}"),
    )?;
    // A body of another size sends another `content-length` than the one signed: the signature fails.
    let (longer, _) = put_to(&url, b"part bytes and more").await?;
    ensure(longer == 403, format!("a longer body on the URL: {longer}"))?;
    let unsigned = krishiv_platform_ext::storage::PartUrl {
        headers: Vec::new(),
        ..url.clone()
    };
    let (missing, _) = put_to(&unsigned, body).await?;
    // MinIO answers 400 (the signed header is missing); S3 answers 403 (the signature fails).
    ensure(
        matches!(missing, 400 | 403),
        format!("the URL without its checksum header: {missing}"),
    )?;
    let (ok, etag) = put_to(&url, body).await?;
    ensure(ok == 200, format!("the signed bytes on the URL: {ok}"))?;
    // The client keeps each part's ETag from its answer; the completion names it.
    let etag = etag.ok_or("no ETag on the part's answer")?;
    backend
        .complete_upload(
            &write,
            &key,
            &id,
            &[UploadedPart {
                number: 1,
                etag,
                checksum_sha256: sha,
            }],
        )
        .await?;
    let got = backend.read(&key, 100).await?;
    ensure(got == body, format!("the completed object: {got:?}"))?;
    let over = backend.part_url(&write, &key, &id, &spec, 16 * 60).await;
    ensure(over.is_err(), format!("a URL past 15 minutes: {over:?}"))
}

/// A `PUT` URL, cut by the `sts` backend for one staging key, takes the bytes whose size and SHA-256 it signs,
/// once.
#[tokio::test]
async fn a_put_url_takes_the_signed_bytes_once() -> Result<(), Error> {
    use krishiv_platform_ext::storage::{AccessMode, Prefix, checksum};
    let minio = Minio::new().await?;
    let backend = minio.sts_backend()?;
    let staging = "o/o1/w/w1/v/v1/.staging/h4";
    let (write, key) = (
        staging_request(AccessMode::Write, staging)?,
        Prefix::key(staging)?,
    );
    let body = b"put bytes";
    let sha = checksum::full_sha256(body);
    let url = backend.put_url(&write, &key, 9, &sha, 300).await?;
    let (other, _) = put_to(&url, b"PUT BYTES").await?;
    ensure(
        other == 400,
        format!("other bytes of its size on the URL: {other}"),
    )?;
    let (ok, _) = put_to(&url, body).await?;
    ensure(ok == 200, format!("the signed bytes on the URL: {ok}"))?;
    let (again, _) = put_to(&url, body).await?;
    ensure(again == 412, format!("a second PUT on the URL: {again}"))?;
    let got = backend.read(&key, 100).await?;
    ensure(got == body, format!("the object: {got:?}"))
}

/// Test 11 on both S3 backends (the `sts` one asks MinIO for every mode a caller may have).
#[tokio::test]
async fn test_11_modes_are_bound_to_their_callers() -> Result<(), Error> {
    let minio = Minio::new().await?;
    caller_binding(&minio.static_backend()?, T1).await?;
    caller_binding(&minio.sts_backend()?, T1).await
}

/// Test 2: a key for one table reaches no other table of the organization, no table whose name only starts the
/// same, and no volume.
#[tokio::test]
async fn test_2_a_table_key_reaches_only_its_table() -> Result<(), Error> {
    let minio = Minio::new().await?;
    seed(&minio).await?;
    let sts = minio.sts_backend()?;
    for mode in [AccessMode::Read, AccessMode::Write] {
        let key = cut(&sts, mode, Caller::Client, T1).await?;
        status(
            &format!("{mode:?} get own"),
            minio.get(&key, &format!("{T1}/data/f")).await?,
            200,
        )?;
        status(
            &format!("{mode:?} list own"),
            minio.list(&key, &format!("{T1}/")).await?,
            200,
        )?;
        for other in [T2, T1X, V1] {
            let file = format!("{other}/data/f");
            status(
                &format!("{mode:?} get {other}"),
                minio.get(&key, &file).await?,
                403,
            )?;
            status(
                &format!("{mode:?} list {other}"),
                minio.list(&key, &format!("{other}/")).await?,
                403,
            )?;
            status(
                &format!("{mode:?} put {other}"),
                minio.put_with(&key, &format!("{other}/n"), b"n").await?,
                403,
            )?;
            status(
                &format!("{mode:?} delete {other}"),
                minio.delete(&key, &file).await?,
                403,
            )?;
        }
        status(
            &format!("{mode:?} list all tables"),
            minio.list(&key, "o/o1/w/w1/t/").await?,
            403,
        )?;
    }
    Ok(())
}

/// Test 3: a `read` key cannot write or delete; a table `write` key cannot delete. The overwrite case (ST15)
/// is staging-only: MinIO's STS refuses the create-only condition keys, so a MinIO `write` key can overwrite
/// (PolicyDialect::Minio); the engine's `If-None-Match: *` is still refused on an existing key.
#[tokio::test]
async fn test_3_read_cannot_write_and_write_cannot_delete() -> Result<(), Error> {
    let minio = Minio::new().await?;
    seed(&minio).await?;
    let sts = minio.sts_backend()?;
    let file = format!("{T1}/data/f");

    let read = cut(&sts, AccessMode::Read, Caller::Client, T1).await?;
    status(
        "read put",
        minio
            .put_with(&read, &format!("{T1}/data/new"), b"n")
            .await?,
        403,
    )?;
    status(
        "read overwrite",
        minio.put_with(&read, &file, b"over").await?,
        403,
    )?;
    status("read delete", minio.delete(&read, &file).await?, 403)?;

    let write = cut(&sts, AccessMode::Write, Caller::Client, T1).await?;
    status("write delete", minio.delete(&write, &file).await?, 403)?;
    status(
        "write new",
        minio
            .put_if_absent(&write, &format!("{T1}/data/new"), b"n")
            .await?,
        200,
    )?;
    status(
        "write if-absent on existing",
        minio.put_if_absent(&write, &file, b"over").await?,
        412,
    )?;
    status("seed kept", minio.get(minio.root_key(), &file).await?, 200)?;

    let commit = cut(&sts, AccessMode::Commit, Caller::CommitPath, T1).await?;
    status(
        "commit metadata",
        minio
            .put_if_absent(&commit, &format!("{T1}/metadata/v1.json"), b"{}")
            .await?,
        200,
    )?;
    status(
        "commit data",
        minio
            .put_with(&commit, &format!("{T1}/data/c"), b"c")
            .await?,
        403,
    )?;
    status("commit delete", minio.delete(&commit, &file).await?, 403)?;

    let maintain = cut(&sts, AccessMode::Maintain, Caller::Housekeeping, T1).await?;
    status(
        "maintain put",
        minio
            .put_with(&maintain, &format!("{T1}/data/m"), b"m")
            .await?,
        403,
    )?;
    status(
        "maintain delete",
        minio.delete(&maintain, &file).await?,
        204,
    )?;
    Ok(())
}

/// Volume paths: `write_files` overwrites and deletes, `delete_files` deletes and cannot put, and none of `read`,
/// `write_files` and `delete_files` gets, puts, deletes or lists the volume's `.staging/` or `.versions/` (a
/// listing of the whole volume still shows their keys, see `policy`'s module doc).
#[tokio::test]
async fn volume_modes_keep_off_staging_and_versions() -> Result<(), Error> {
    let minio = Minio::new().await?;
    for k in ["f", ".staging/h", ".versions/x/1"] {
        minio.put(&format!("{V1}/{k}"), b"v").await?;
    }
    let sts = minio.sts_backend()?;
    let files = cut(&sts, AccessMode::WriteFiles, Caller::Client, V1).await?;
    status(
        "write_files overwrite",
        minio.put_with(&files, &format!("{V1}/f"), b"w").await?,
        200,
    )?;
    let deleter = cut(&sts, AccessMode::DeleteFiles, Caller::Client, V1).await?;
    status(
        "delete_files put",
        minio.put_with(&deleter, &format!("{V1}/g"), b"g").await?,
        403,
    )?;
    status(
        "delete_files delete",
        minio.delete(&deleter, &format!("{V1}/f")).await?,
        204,
    )?;
    let reader = cut(&sts, AccessMode::Read, Caller::Client, V1).await?;
    status(
        "read get",
        minio.get(&reader, &format!("{V1}/f")).await?,
        404,
    )?;
    status(
        "write_files put under .staging",
        minio
            .put_with(&files, &format!("{V1}/.staging/new"), b"n")
            .await?,
        403,
    )?;
    for (name, key) in [
        ("read", &reader),
        ("write_files", &files),
        ("delete_files", &deleter),
    ] {
        for hidden in [".staging/h", ".versions/x/1"] {
            let path = format!("{V1}/{hidden}");
            status(
                &format!("{name} get {hidden}"),
                minio.get(key, &path).await?,
                403,
            )?;
            status(
                &format!("{name} delete {hidden}"),
                minio.delete(key, &path).await?,
                403,
            )?;
        }
        for folder in [".staging/", ".versions/"] {
            status(
                &format!("{name} list {folder}"),
                minio.list(key, &format!("{V1}/{folder}")).await?,
                403,
            )?;
        }
        status(
            &format!("{name} list the volume"),
            minio.list(key, &format!("{V1}/")).await?,
            200,
        )?;
    }
    Ok(())
}

/// A `stage` key puts new files under its one load attempt and does nothing else, there or anywhere. (Create-only
/// is the `aws` dialect's: MinIO's policy cannot ask it, see `policy`'s module doc.)
#[tokio::test]
async fn a_stage_key_only_puts_under_its_attempt() -> Result<(), Error> {
    const LOADS: &str = "o/o1/w/w1/_staging/loads";
    let minio = Minio::new().await?;
    seed(&minio).await?;
    let own = format!("{LOADS}/op1/1");
    let elsewhere = [
        format!("{LOADS}/op1/2"),
        format!("{LOADS}/op1/10"),
        format!("{LOADS}/op2/1"),
        T1.to_owned(),
        V1.to_owned(),
        format!("{V1}/.staging"),
    ];
    for folder in &elsewhere {
        minio.put(&format!("{folder}/f"), b"theirs").await?;
    }
    let sts = minio.sts_backend()?;
    let key = cut(&sts, AccessMode::Stage, Caller::Ingest, &own).await?;
    let file = format!("{own}/f");
    status("put own", minio.put_with(&key, &file, b"n").await?, 200)?;
    for folder in elsewhere.iter().chain([&own]) {
        let file = format!("{folder}/f");
        if *folder != own {
            let put = minio.put_with(&key, &format!("{folder}/n"), b"n").await?;
            status(&format!("put {folder}"), put, 403)?;
            status(
                &format!("overwrite {folder}"),
                minio.put_with(&key, &file, b"n").await?,
                403,
            )?;
        }
        status(&format!("get {folder}"), minio.get(&key, &file).await?, 403)?;
        status(
            &format!("delete {folder}"),
            minio.delete(&key, &file).await?,
            403,
        )?;
        status(
            &format!("list {folder}"),
            minio.list(&key, &format!("{folder}/")).await?,
            403,
        )?;
    }
    Ok(())
}

/// Test 7: an expired key is refused. Keys live at least 900 s (MinIO's STS floor too), so this waits that long:
/// run with `--run-ignored only` (nightly).
#[tokio::test]
#[ignore = "waits 15 minutes for a key to expire"]
async fn test_7_an_expired_key_is_refused() -> Result<(), Error> {
    let minio = Minio::new().await?;
    seed(&minio).await?;
    let key = cut(&minio.sts_backend()?, AccessMode::Read, Caller::Client, T1).await?;
    let file = format!("{T1}/data/f");
    status("fresh key", minio.get(&key, &file).await?, 200)?;
    let expires = key.expires_at.ok_or("an sts key has an expiry")?;
    let wait = expires.duration_since(jiff::Timestamp::now()) + jiff::SignedDuration::from_secs(5);
    tokio::time::sleep(wait.unsigned_abs()).await;
    let got = minio.get(&key, &file).await?;
    ensure(matches!(got, 400 | 403), format!("expired key: HTTP {got}"))
}

/// The version keeper's two calls on a bucket that keeps versions: every version of every object under a folder is
/// listed, a delete marker is not one, and a listed version that is no longer current is copied by its id.
#[tokio::test]
async fn a_versioned_bucket_lists_old_versions_and_copies_one() -> Result<(), Error> {
    let minio = Minio::new().await?;
    let on =
        b"<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>".to_vec();
    let set = minio
        .send(
            minio.root_key(),
            Method::Put,
            "",
            on,
            &[("versioning", "")],
            &[],
        )
        .await?;
    status("enable versioning", set.status, 200)?;
    let key = format!("{V1}/a b+c");
    minio.put(&key, b"one").await?;
    minio.put(&key, b"second").await?;
    let gone = format!("{V1}/gone");
    minio.put(&gone, b"x").await?;
    let backend = minio.static_backend()?;
    backend.delete(&Prefix::key(&gone)?).await?;

    let page = backend.list_versions(&Prefix::folder(V1)?, None).await?;
    ensure(page.next.is_none(), "one page")?;
    let listed: Vec<_> = page
        .versions
        .iter()
        .map(|v| (v.key.as_str(), v.size, v.latest))
        .collect();
    ensure(
        listed
            == [
                (key.as_str(), 6, true),
                (key.as_str(), 3, false),
                (gone.as_str(), 1, false),
            ],
        format!("listed {listed:?}"),
    )?;

    let old = &page.versions[1];
    let target = format!("{V1}/.versions/f/1");
    let mut copy = CopyRequest::new(Prefix::key(&key)?, Prefix::key(&target)?);
    copy.source_version = Some(old.version_id.clone());
    backend.copy_with(&copy).await?;
    let kept = backend.stat(&Prefix::key(&target)?).await?;
    ensure(
        kept.as_ref().is_some_and(|o| o.size == 3),
        format!("the copy: {kept:?}"),
    )
}

#[tokio::test]
async fn sts_records_every_key_before_it_hands_it_out() -> Result<(), Error> {
    let minio = Minio::new().await?;
    records_every_key(|recorder| minio.sts_backend_with(recorder), T1).await
}
