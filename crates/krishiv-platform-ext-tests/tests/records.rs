// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The suite's record case on the `sts` backend over an STS in memory, so it runs without a MinIO;
//! `tests/minio.rs` has it on a real one.

use std::sync::atomic::{AtomicU32, Ordering};

use krishiv_platform_ext::storage::sigv4::HttpRequest;
use krishiv_platform_ext::storage::{
    Caller, HttpResponse, KEY_TTL_FLOOR, S3Store, S3Transport, StorageBackend, StorageError,
    StsBackend, VendedKey,
};
use krishiv_platform_ext_tests::suite::{records_every_key, request};
use krishiv_platform_ext_tests::{Error, ensure};

const PREFIX: &str = "o/1/w/2/v/3";

/// An STS that cuts a new key at each request.
#[derive(Debug, Default)]
struct Sts(AtomicU32);

impl S3Transport for Sts {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, std::io::Error> {
        let n = self.0.fetch_add(1, Ordering::Relaxed);
        let ends = jiff::Timestamp::now() + KEY_TTL_FLOOR;
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: format!(
                "<Credentials><AccessKeyId>cut-{n}</AccessKeyId><SecretAccessKey>s</SecretAccessKey>\
                 <SessionToken>t</SessionToken><Expiration>{ends}</Expiration></Credentials>"
            )
            .into_bytes(),
        })
    }
}

fn store() -> Result<S3Store<Sts>, StorageError> {
    let key = VendedKey {
        access_key_id: "install".to_owned(),
        secret_access_key: "secret".to_owned(),
        session_token: None,
        expires_at: None,
    };
    S3Store::new(
        Sts::default(),
        "http://s3:9000",
        "us-east-1",
        "lake",
        "",
        key,
    )
}

#[tokio::test]
async fn the_sts_backend_records_every_key() -> Result<(), Error> {
    records_every_key(
        |recorder| {
            Ok(StsBackend::with_recorder(
                store()?,
                "http://s3:9000",
                None,
                KEY_TTL_FLOOR,
                recorder,
            )?)
        },
        PREFIX,
    )
    .await
}

#[tokio::test]
#[expect(deprecated, reason = "the constructor of 0.1 is what is tested")]
async fn a_backend_made_without_a_recorder_hands_out_nothing() -> Result<(), Error> {
    let backend = StsBackend::new(store()?, "http://s3:9000", None, KEY_TTL_FLOOR)?;
    let asked = request(
        krishiv_platform_ext::storage::AccessMode::Read,
        Caller::Client,
        PREFIX,
    )?;
    let got = backend.cut_key(&asked).await.map(|_| "a key");
    ensure(
        matches!(got, Err(StorageError::NotRecorded { .. })),
        format!("{got:?}"),
    )
}
