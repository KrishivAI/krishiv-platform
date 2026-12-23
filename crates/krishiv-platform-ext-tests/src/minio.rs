// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A fresh bucket per test on a real MinIO (3, 7 on MinIO in CI).
//!
//! CI starts MinIO (pinned by digest) and sets [`ENDPOINT_VAR`], [`ACCESS_KEY_VAR`] and [`SECRET_KEY_VAR`] to its
//! loopback endpoint and root user. Locally:
//! `docker run -d --rm --tmpfs /data -p 127.0.0.1:9000:9000 -e MINIO_ROOT_USER=minio-root
//! -e MINIO_ROOT_PASSWORD=minio-root-secret <image> server /data`, then export the three variables.

use std::sync::atomic::{AtomicU32, Ordering};

use krishiv_platform_ext::storage::policy::PolicyDialect;
use krishiv_platform_ext::storage::sigv4::{self, Credentials, HttpRequest, Method, Scope};
use krishiv_platform_ext::storage::{
    HttpResponse, KEY_TTL_FLOOR, KeyCut, KeyRecorder, RecordError, S3Store, S3Transport,
    StaticBackend, StsBackend, VendedKey,
};

use crate::http::TcpTransport;
use crate::suite::Fixture;
use crate::{Error, ensure};

/// The MinIO endpoint, `http://127.0.0.1:<port>`.
pub const ENDPOINT_VAR: &str = "KRISHIV_PLATFORM_TEST_S3_ENDPOINT";
/// The MinIO root user's access key.
pub const ACCESS_KEY_VAR: &str = "KRISHIV_PLATFORM_TEST_S3_ACCESS_KEY";
/// The MinIO root user's secret key.
pub const SECRET_KEY_VAR: &str = "KRISHIV_PLATFORM_TEST_S3_SECRET_KEY";

/// MinIO's region.
pub const REGION: &str = "us-east-1";

/// The root folder inside each test bucket (so every key the backends send carries a root).
pub const ROOT: &str = "lake/";

/// Takes the record of every key and keeps none: the records have tests of their own.
#[derive(Debug, Clone, Copy)]
pub struct Unkept;

impl KeyRecorder for Unkept {
    async fn record(&self, _: KeyCut) -> Result<(), RecordError> {
        Ok(())
    }
}

/// A test's own bucket on the MinIO of [`ENDPOINT_VAR`].
#[derive(Debug)]
pub struct Minio {
    endpoint: String,
    host: String,
    bucket: String,
    root_key: VendedKey,
}

fn var(name: &str) -> Result<String, Error> {
    std::env::var(name).map_err(|_| {
        format!(
            "{name} is not set: the storage isolation tests need a real MinIO, never a skip \
             (see krishiv-platform-ext-tests' minio module for the docker command)"
        )
        .into()
    })
}

/// A bucket name no other test of this run or another uses.
fn bucket_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let nanos = jiff::Timestamp::now().as_nanosecond().unsigned_abs() % 1_000_000_000_000;
    format!("kt-{}-{nanos}-{n}", std::process::id())
}

impl Minio {
    /// Makes a fresh bucket.
    ///
    /// # Errors
    /// When the variables are not set or MinIO refuses the bucket.
    pub async fn new() -> Result<Self, Error> {
        let endpoint = var(ENDPOINT_VAR)?;
        let host = endpoint
            .strip_prefix("http://")
            .ok_or("the MinIO endpoint is http://host:port")?
            .trim_end_matches('/')
            .to_owned();
        let minio = Self {
            endpoint,
            host,
            bucket: bucket_name(),
            root_key: VendedKey {
                access_key_id: var(ACCESS_KEY_VAR)?,
                secret_access_key: var(SECRET_KEY_VAR)?,
                session_token: None,
                expires_at: None,
            },
        };
        let made = minio
            .send(&minio.root_key, Method::Put, "", Vec::new(), &[], &[])
            .await?;
        ensure(
            made.status == 200,
            format!("create bucket: HTTP {}", made.status),
        )?;
        Ok(minio)
    }

    /// The bucket.
    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The root user's key.
    #[must_use]
    pub fn root_key(&self) -> &VendedKey {
        &self.root_key
    }

    /// A store on the bucket under [`ROOT`], with the root user's key.
    ///
    /// # Errors
    /// When the store refuses its configuration.
    pub fn store(&self) -> Result<S3Store<TcpTransport>, Error> {
        self.store_over(TcpTransport)
    }

    /// As [`Minio::store`], over `transport`.
    ///
    /// # Errors
    /// As [`Minio::store`].
    pub fn store_over<T: S3Transport>(&self, transport: T) -> Result<S3Store<T>, Error> {
        Ok(S3Store::new(
            transport,
            &self.endpoint,
            REGION,
            &self.bucket,
            ROOT,
            self.root_key.clone(),
        )?)
    }

    /// A `static` backend on [`Minio::store`].
    ///
    /// # Errors
    /// As [`Minio::store`].
    pub fn static_backend(&self) -> Result<StaticBackend<TcpTransport>, Error> {
        Ok(StaticBackend::new(self.store()?))
    }

    /// An `sts` backend on [`Minio::store`], asking MinIO's own STS, in the MinIO dialect.
    ///
    /// # Errors
    /// As [`Minio::store`].
    pub fn sts_backend(&self) -> Result<StsBackend<TcpTransport, Unkept>, Error> {
        self.sts_backend_in(PolicyDialect::Minio)
    }

    /// An `sts` backend on [`Minio::store`], asking MinIO's own STS, in `dialect`.
    ///
    /// # Errors
    /// As [`Minio::store`].
    pub fn sts_backend_in(
        &self,
        dialect: PolicyDialect,
    ) -> Result<StsBackend<TcpTransport, Unkept>, Error> {
        Ok(
            StsBackend::with_recorder(self.store()?, &self.endpoint, None, KEY_TTL_FLOOR, Unkept)?
                .with_dialect(dialect),
        )
    }

    /// As [`Minio::sts_backend`], with `recorder`.
    ///
    /// # Errors
    /// As [`Minio::store`].
    pub fn sts_backend_with<R: KeyRecorder>(
        &self,
        recorder: R,
    ) -> Result<StsBackend<TcpTransport, R>, Error> {
        let backend = StsBackend::with_recorder(
            self.store()?,
            &self.endpoint,
            None,
            KEY_TTL_FLOOR,
            recorder,
        )?;
        Ok(backend.with_dialect(PolicyDialect::Minio))
    }

    /// Sends a request signed with `key` on `key_in_bucket` (`""` for the bucket itself).
    ///
    /// # Errors
    /// When the request cannot be signed or sent.
    pub async fn send(
        &self,
        key: &VendedKey,
        method: Method,
        key_in_bucket: &str,
        body: Vec<u8>,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<HttpResponse, Error> {
        let path = if key_in_bucket.is_empty() {
            format!("/{}", self.bucket)
        } else {
            format!("/{}/{key_in_bucket}", self.bucket)
        };
        let mut request = HttpRequest::new(method, "http", &self.host, &path);
        request.query = query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        request.headers = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        request.body = body;
        let credentials = Credentials {
            access_key_id: &key.access_key_id,
            secret_access_key: &key.secret_access_key,
            session_token: key.session_token.as_deref(),
        };
        let scope = Scope {
            region: REGION,
            service: "s3",
            content_sha256_header: true,
        };
        sigv4::sign(&mut request, &credentials, &scope, jiff::Timestamp::now())?;
        Ok(TcpTransport.send(request).await?)
    }

    /// `GetObject` of `key_in_root` with `key`: the HTTP status.
    ///
    /// # Errors
    /// As [`Minio::send`].
    pub async fn get(&self, key: &VendedKey, key_in_root: &str) -> Result<u16, Error> {
        let path = format!("{ROOT}{key_in_root}");
        Ok(self
            .send(key, Method::Get, &path, Vec::new(), &[], &[])
            .await?
            .status)
    }

    /// `PutObject` of `key_in_root` with `key`: the HTTP status.
    ///
    /// # Errors
    /// As [`Minio::send`].
    pub async fn put_with(
        &self,
        key: &VendedKey,
        key_in_root: &str,
        body: &[u8],
    ) -> Result<u16, Error> {
        let path = format!("{ROOT}{key_in_root}");
        Ok(self
            .send(key, Method::Put, &path, body.to_vec(), &[], &[])
            .await?
            .status)
    }

    /// `PutObject` with `If-None-Match: *`, as the engine writes a table file (EN-S7): the HTTP status.
    ///
    /// # Errors
    /// As [`Minio::send`].
    pub async fn put_if_absent(
        &self,
        key: &VendedKey,
        key_in_root: &str,
        body: &[u8],
    ) -> Result<u16, Error> {
        let path = format!("{ROOT}{key_in_root}");
        Ok(self
            .send(
                key,
                Method::Put,
                &path,
                body.to_vec(),
                &[],
                &[("if-none-match", "*")],
            )
            .await?
            .status)
    }

    /// `DeleteObject` of `key_in_root` with `key`: the HTTP status.
    ///
    /// # Errors
    /// As [`Minio::send`].
    pub async fn delete(&self, key: &VendedKey, key_in_root: &str) -> Result<u16, Error> {
        let path = format!("{ROOT}{key_in_root}");
        Ok(self
            .send(key, Method::Delete, &path, Vec::new(), &[], &[])
            .await?
            .status)
    }

    /// `ListObjectsV2` of the prefix `prefix_in_root` with `key`: the HTTP status.
    ///
    /// # Errors
    /// As [`Minio::send`].
    pub async fn list(&self, key: &VendedKey, prefix_in_root: &str) -> Result<u16, Error> {
        let prefix = format!("{ROOT}{prefix_in_root}");
        Ok(self
            .send(
                key,
                Method::Get,
                "",
                Vec::new(),
                &[("list-type", "2"), ("prefix", &prefix)],
                &[],
            )
            .await?
            .status)
    }
}

impl Fixture for Minio {
    async fn put(&self, key: &str, body: &[u8]) -> Result<(), Error> {
        let status = self.put_with(&self.root_key, key, body).await?;
        ensure(status == 200, format!("put {key}: HTTP {status}"))
    }
}
