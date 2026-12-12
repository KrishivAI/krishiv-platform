// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! AWS Signature Version 4 (header and query forms) for the `static` and `sts` backends (no cloud SDK).
//!
//! [`HttpRequest`] is the one request shape the S3 backends build and an injected transport sends; [`sign`] adds
//! `x-amz-date`, the session token, `x-amz-content-sha256` (S3) and `Authorization`; [`presign`] signs in the
//! query instead, a pre-signed URL. The path and query are kept
//! raw and encoded once here ([`HttpRequest::encoded_path`], [`HttpRequest::encoded_query`]), so what is signed is
//! what is sent. Tests: AWS's signing test suite (awslabs/aws-c-auth `aws-signing-test-suite/v4`) and S3 requests
//! cross-checked with botocore 1.40.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use super::StorageError;

/// The SHA-256 of an empty payload, in hex.
pub const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// An HTTP method the S3 backends use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `GET`.
    Get,
    /// `HEAD`.
    Head,
    /// `PUT`.
    Put,
    /// `POST`.
    Post,
    /// `DELETE`.
    Delete,
}

impl Method {
    /// The method's name on the wire.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Put => "PUT",
            Self::Post => "POST",
            Self::Delete => "DELETE",
        }
    }
}

/// A request for an injected transport to send, with its path and query still raw. Its `Debug` hides the
/// signature and the session token (a signed request can be replayed for 15 minutes) and prints the body's length
/// only.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// The method.
    pub method: Method,
    /// `http` or `https`.
    pub scheme: String,
    /// The host, with `:port` when it is not the scheme's default; sent and signed as the `host` header.
    pub host: String,
    /// The raw path, starting with `/` (an S3 path-style request: `/<bucket>/<key>`).
    pub path: String,
    /// The raw query parameters.
    pub query: Vec<(String, String)>,
    /// The headers; names in any case.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    /// The most bytes of the answer's body the transport may take in
    /// ([`S3Transport::send`](super::S3Transport::send)); `None` for no limit. Not sent, not signed.
    pub max_response_body: Option<u64>,
}

/// Names whose values never reach a `Debug` print: request and response headers, and query parameters (a
/// presigned request), compared without case.
const SECRET_FIELDS: [&str; 3] = ["authorization", "x-amz-security-token", "x-amz-signature"];

/// `pairs` for a `Debug` print, with the values of [`SECRET_FIELDS`] redacted.
pub(crate) fn redacted(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(k, v)| {
            let hidden = SECRET_FIELDS.iter().any(|s| k.eq_ignore_ascii_case(s));
            (k.as_str(), if hidden { "<redacted>" } else { v.as_str() })
        })
        .collect()
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("path", &self.path)
            .field("query", &redacted(&self.query))
            .field("headers", &redacted(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

impl HttpRequest {
    /// A request with no query, headers or body.
    #[must_use]
    pub fn new(method: Method, scheme: &str, host: &str, path: &str) -> Self {
        Self {
            method,
            scheme: scheme.to_owned(),
            host: host.to_owned(),
            path: path.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: Vec::new(),
            max_response_body: None,
        }
    }

    /// The path with each segment URI-encoded once (S3 does not double-encode), `/` kept.
    #[must_use]
    pub fn encoded_path(&self) -> String {
        uri_encode(&self.path, false)
    }

    /// The query in canonical form: each name and value URI-encoded, sorted by name then value.
    #[must_use]
    pub fn encoded_query(&self) -> String {
        let mut pairs: Vec<(String, String)> = self
            .query
            .iter()
            .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
            .collect();
        pairs.sort();
        pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// The full URL to send.
    #[must_use]
    pub fn url(&self) -> String {
        let query = self.encoded_query();
        if query.is_empty() {
            format!("{}://{}{}", self.scheme, self.host, self.encoded_path())
        } else {
            format!(
                "{}://{}{}?{query}",
                self.scheme,
                self.host,
                self.encoded_path()
            )
        }
    }

    /// The first header named `name` (any case).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn set_header(&mut self, name: &str, value: String) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value));
    }
}

/// The credentials a request is signed with.
#[derive(Clone, Copy)]
pub struct Credentials<'a> {
    /// The access key id.
    pub access_key_id: &'a str,
    /// The secret access key.
    pub secret_access_key: &'a str,
    /// The session token of a temporary key.
    pub session_token: Option<&'a str>,
}

impl std::fmt::Debug for Credentials<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field("session_token", &self.session_token.map(|_| "<redacted>"))
            .finish()
    }
}

/// Where a signature is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    /// The region (`us-east-1` for MinIO's default).
    pub region: &'a str,
    /// The service (`s3`, `sts`).
    pub service: &'a str,
    /// Whether to send and sign `x-amz-content-sha256` (S3 requires it).
    pub content_sha256_header: bool,
}

/// Signs `request` at `now`: sets `host`, `x-amz-date`, `x-amz-security-token` (a temporary key),
/// `x-amz-content-sha256` (when the scope asks) and `Authorization`, replacing any earlier ones.
///
/// # Errors
/// [`StorageError::Signing`] when the HMAC cannot be keyed (it takes keys of any length, so this does not happen).
pub fn sign(
    request: &mut HttpRequest,
    credentials: &Credentials<'_>,
    scope: &Scope<'_>,
    now: jiff::Timestamp,
) -> Result<(), StorageError> {
    let amz_date = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let date = amz_date.get(..8).unwrap_or_default().to_owned();
    let payload_hash = hex(&Sha256::digest(&request.body));

    request
        .headers
        .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
    let host = request.host.clone();
    request.set_header("host", host);
    request.set_header("x-amz-date", amz_date.clone());
    if let Some(token) = credentials.session_token {
        request.set_header("x-amz-security-token", token.to_owned());
    }
    if scope.content_sha256_header {
        request.set_header("x-amz-content-sha256", payload_hash.clone());
    }

    let (canonical, signed_headers) = canonical_request(request, &payload_hash);
    let credential_scope = format!("{date}/{}/{}/aws4_request", scope.region, scope.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let signature = hex(&hmac(
        &signing_key(credentials, scope, &date)?,
        string_to_sign.as_bytes(),
    )?);
    request.headers.push((
        "authorization".to_owned(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            credentials.access_key_id
        ),
    ));
    Ok(())
}

/// The longest a pre-signed URL may be valid, in seconds (SigV4's limit, seven days).
pub const MAX_PRESIGN_SECS: u32 = 604_800;

/// Signs `request` in its query, a pre-signed URL valid `expires_secs` from `now`: adds `X-Amz-Algorithm`,
/// `X-Amz-Credential`, `X-Amz-Date`, `X-Amz-Expires`, `X-Amz-SignedHeaders`, `X-Amz-Security-Token` (a temporary
/// key) and `X-Amz-Signature`, replacing any earlier ones. The payload is `UNSIGNED-PAYLOAD`. `host` and every
/// header already on the request are signed, so whoever sends the URL must send those headers with those values
/// (a part's `x-amz-checksum-sha256` makes the store refuse other bytes). [`HttpRequest::url`] is then the URL.
///
/// # Errors
/// [`StorageError::Signing`] when `expires_secs` is 0 or past [`MAX_PRESIGN_SECS`].
pub fn presign(
    request: &mut HttpRequest,
    credentials: &Credentials<'_>,
    scope: &Scope<'_>,
    now: jiff::Timestamp,
    expires_secs: u32,
) -> Result<(), StorageError> {
    if expires_secs == 0 || expires_secs > MAX_PRESIGN_SECS {
        return Err(StorageError::Signing {
            reason: "a pre-signed URL is valid between one second and seven days",
        });
    }
    let amz_date = now.strftime("%Y%m%dT%H%M%SZ").to_string();
    let date = amz_date.get(..8).unwrap_or_default().to_owned();
    request.headers.retain(|(k, _)| {
        !(k.eq_ignore_ascii_case("authorization")
            || k.eq_ignore_ascii_case("x-amz-date")
            || k.eq_ignore_ascii_case("x-amz-content-sha256")
            || k.eq_ignore_ascii_case("x-amz-security-token"))
    });
    request.query.retain(|(k, _)| !k.starts_with("X-Amz-"));
    let host = request.host.clone();
    request.set_header("host", host);

    let credential_scope = format!("{date}/{}/{}/aws4_request", scope.region, scope.service);
    let mut names: Vec<String> = request
        .headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    names.sort();
    names.dedup();
    let mut query = vec![
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
        (
            "X-Amz-Credential",
            format!("{}/{credential_scope}", credentials.access_key_id),
        ),
        ("X-Amz-Date", amz_date.clone()),
        ("X-Amz-Expires", expires_secs.to_string()),
        ("X-Amz-SignedHeaders", names.join(";")),
    ];
    if let Some(token) = credentials.session_token {
        query.push(("X-Amz-Security-Token", token.to_owned()));
    }
    request
        .query
        .extend(query.into_iter().map(|(k, v)| (k.to_owned(), v)));

    let (canonical, _) = canonical_request(request, "UNSIGNED-PAYLOAD");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let signature = hex(&hmac(
        &signing_key(credentials, scope, &date)?,
        string_to_sign.as_bytes(),
    )?);
    request
        .query
        .push(("X-Amz-Signature".to_owned(), signature));
    Ok(())
}

fn signing_key(
    credentials: &Credentials<'_>,
    scope: &Scope<'_>,
    date: &str,
) -> Result<Vec<u8>, StorageError> {
    let secret = format!("AWS4{}", credentials.secret_access_key);
    let mut key = hmac(secret.as_bytes(), date.as_bytes())?;
    for part in [scope.region, scope.service, "aws4_request"] {
        key = hmac(&key, part.as_bytes())?;
    }
    Ok(key)
}

/// The canonical request and its signed-header list: every header of the request, names lower-cased, values
/// trimmed with inner runs of spaces folded to one, repeated names joined with `,`.
fn canonical_request(request: &HttpRequest, payload_hash: &str) -> (String, String) {
    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in &request.headers {
        let name = name.to_ascii_lowercase();
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match headers.iter_mut().find(|(k, _)| *k == name) {
            Some((_, existing)) => {
                existing.push(',');
                existing.push_str(&value);
            }
            None => headers.push((name, value)),
        }
    }
    headers.sort();
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        request.method.as_str(),
        request.encoded_path(),
        request.encoded_query(),
    );
    (canonical, signed_headers)
}

/// URI-encodes per SigV4: unreserved characters (`A-Z a-z 0-9 - _ . ~`) are kept, `/` is kept unless
/// `encode_slash`, every other byte becomes `%XX` (upper-case hex).
pub(crate) fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (byte == b'/' && !encode_slash);
        if keep {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(HEX_UPPER[usize::from(byte >> 4)]);
            out.push(HEX_UPPER[usize::from(byte & 0x0f)]);
        }
    }
    out
}

const HEX_UPPER: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F',
];

/// Lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX_LOWER[usize::from(byte >> 4)]));
        out.push(char::from(HEX_LOWER[usize::from(byte & 0x0f)]));
    }
    out
}

fn hmac(key: &[u8], data: &[u8]) -> Result<Vec<u8>, StorageError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| StorageError::Signing {
        reason: "the HMAC key was refused",
    })?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test fixture that does not parse fails the test at once"
    )]

    use super::{Credentials, HttpRequest, MAX_PRESIGN_SECS, Method, Scope, presign, sign};

    const KEY: Credentials<'static> = Credentials {
        access_key_id: "AKIDEXAMPLE",
        secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        session_token: None,
    };

    fn at() -> jiff::Timestamp {
        "2015-08-30T12:36:00Z".parse().unwrap()
    }

    fn signature(request: &HttpRequest) -> &str {
        let auth = request.header("authorization").unwrap();
        auth.rsplit("Signature=").next().unwrap()
    }

    const S3: Scope<'static> = Scope {
        region: "us-east-1",
        service: "s3",
        content_sha256_header: true,
    };

    /// AWS's example of a pre-signed `GET` (S3 docs, "Authenticating Requests: Using Query Parameters").
    #[test]
    fn aws_example_presigned_get() {
        let key = Credentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE",
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            session_token: None,
        };
        let mut request = HttpRequest::new(
            Method::Get,
            "https",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
        );
        let now = "2013-05-24T00:00:00Z".parse().unwrap();
        presign(&mut request, &key, &S3, now, 86_400).unwrap();
        assert_eq!(
            request.url(),
            "https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-Signature=\
             aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404&X-Amz-SignedHeaders=host"
        );
    }

    /// A part's URL with a session token and the part's checksum signed, as botocore 1.40's
    /// `S3SigV4QueryAuth` signs it.
    #[test]
    fn presigned_part_put_matches_botocore() {
        let key = Credentials {
            session_token: Some("token/with+chars="),
            ..KEY
        };
        let mut request = HttpRequest::new(
            Method::Put,
            "http",
            "127.0.0.1:19310",
            "/bucket/root/v/vol 1/.staging/h1",
        );
        request.query = vec![
            ("partNumber".into(), "3".into()),
            ("uploadId".into(), "up+id".into()),
        ];
        request.headers.push((
            "x-amz-checksum-sha256".into(),
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=".into(),
        ));
        let now = "2026-12-04T07:25:21Z".parse().unwrap();
        presign(&mut request, &key, &S3, now, 900).unwrap();
        let url = request.url();
        assert!(
            url.ends_with(
                "X-Amz-Signature=dc05e7af5d73f1909e4f98f29f22384e2d62ee213621e4857a809db254f43155\
                 &X-Amz-SignedHeaders=host%3Bx-amz-checksum-sha256&partNumber=3&uploadId=up%2Bid"
            ),
            "{url}"
        );
        assert!(url.contains("X-Amz-Security-Token=token%2Fwith%2Bchars%3D"));
        assert!(request.header("authorization").is_none());
        // Signing again replaces the earlier signature rather than adding a second.
        presign(&mut request, &key, &S3, now, 900).unwrap();
        assert_eq!(request.url(), url);
    }

    #[test]
    fn a_presigned_url_lasts_one_second_to_seven_days() {
        let mut request = HttpRequest::new(Method::Get, "https", "h", "/k");
        for secs in [0, MAX_PRESIGN_SECS + 1] {
            assert!(presign(&mut request, &KEY, &S3, at(), secs).is_err());
        }
        presign(&mut request, &KEY, &S3, at(), MAX_PRESIGN_SECS).unwrap();
    }

    #[test]
    fn aws_suite_get_vanilla() {
        let mut request = HttpRequest::new(Method::Get, "https", "example.amazonaws.com", "/");
        let scope = Scope {
            region: "us-east-1",
            service: "service",
            content_sha256_header: false,
        };
        sign(&mut request, &KEY, &scope, at()).unwrap();
        assert_eq!(
            request.header("authorization").unwrap(),
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        assert_eq!(request.header("x-amz-date"), Some("20150830T123600Z"));
    }

    #[test]
    fn aws_suite_post_form_with_signed_body() {
        let mut request = HttpRequest::new(Method::Post, "https", "example.amazonaws.com", "/");
        request.headers = vec![
            (
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            ),
            ("Content-Length".to_owned(), "13".to_owned()),
        ];
        request.body = b"Param1=value1".to_vec();
        let scope = Scope {
            region: "us-east-1",
            service: "service",
            content_sha256_header: true,
        };
        sign(&mut request, &KEY, &scope, at()).unwrap();
        assert_eq!(
            request.header("x-amz-content-sha256"),
            Some("9095672bbd1f56dfc5b65f3e153adc8731a4a654192329106275f4c7b24d0b6e")
        );
        assert_eq!(
            signature(&request),
            "d3875051da38690788ef43de4db0d8f280229d82040bfac253562e56c3f20e0b"
        );
    }

    #[test]
    fn s3_list_with_a_session_token_and_encoded_query() {
        let mut request = HttpRequest::new(Method::Get, "http", "127.0.0.1:9000", "/bucket");
        request.query = vec![
            ("list-type".to_owned(), "2".to_owned()),
            ("prefix".to_owned(), "org/ws/t 1/".to_owned()),
            ("continuation-token".to_owned(), "a+b".to_owned()),
        ];
        let key = Credentials {
            session_token: Some("TOKEN/x+y="),
            ..KEY
        };
        let scope = Scope {
            region: "us-east-1",
            service: "s3",
            content_sha256_header: true,
        };
        sign(&mut request, &key, &scope, at()).unwrap();
        assert_eq!(
            request.encoded_query(),
            "continuation-token=a%2Bb&list-type=2&prefix=org%2Fws%2Ft%201%2F"
        );
        assert!(
            request.header("authorization").unwrap().contains(
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token,"
            )
        );
        assert_eq!(
            signature(&request),
            "a0b528a951867eb630d3a6b0c15fff5b6f1be690da516b89e5cec8eca75f77b6"
        );
        assert_eq!(
            request.url(),
            "http://127.0.0.1:9000/bucket?continuation-token=a%2Bb&list-type=2&prefix=org%2Fws%2Ft%201%2F"
        );
    }

    #[test]
    fn s3_create_only_copy_with_an_encoded_key() {
        let mut request = HttpRequest::new(
            Method::Put,
            "http",
            "127.0.0.1:9000",
            "/bucket/org/ws/a b.parquet",
        );
        request.headers = vec![
            (
                "x-amz-copy-source".to_owned(),
                "/bucket/org/ws/src".to_owned(),
            ),
            ("If-None-Match".to_owned(), "*".to_owned()),
            ("Authorization".to_owned(), "stale".to_owned()),
        ];
        let scope = Scope {
            region: "us-east-1",
            service: "s3",
            content_sha256_header: true,
        };
        sign(&mut request, &KEY, &scope, at()).unwrap();
        assert_eq!(request.encoded_path(), "/bucket/org/ws/a%20b.parquet");
        assert_eq!(
            request
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .count(),
            1
        );
        assert_eq!(
            signature(&request),
            "8d81c788de22d974a22564e844ebd41ce597794417909b24ad02661880a6c289"
        );
    }

    #[test]
    fn header_values_are_folded_and_repeats_joined() {
        let mut request = HttpRequest::new(Method::Get, "http", "h", "/");
        request.headers = vec![
            ("X-A".to_owned(), "  one   two ".to_owned()),
            ("x-a".to_owned(), "three".to_owned()),
        ];
        let (canonical, signed) = super::canonical_request(&request, "p");
        assert!(canonical.contains("x-a:one two,three\n"));
        assert_eq!(signed, "x-a");
    }

    #[test]
    fn request_debug_hides_the_signature_token_and_body() {
        let mut r = HttpRequest::new(Method::Post, "https", "sts.example", "/");
        r.headers = vec![
            (
                "Authorization".into(),
                "AWS4-HMAC-SHA256 Signature=deadbeef".into(),
            ),
            ("X-Amz-Security-Token".into(), "tok-secret".into()),
            ("x-amz-date".into(), "20261201T000000Z".into()),
        ];
        r.query = vec![("X-Amz-Signature".into(), "sig-secret".into())];
        r.body = b"Action=AssumeRole&secret-body".to_vec();
        let shown = format!("{r:?}");
        for secret in ["deadbeef", "tok-secret", "sig-secret", "secret-body"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(
            shown.contains("20261201T000000Z") && shown.contains("body_len: 29"),
            "{shown}"
        );
    }

    #[test]
    fn credentials_debug_hides_the_secret() {
        let shown = format!(
            "{:?}",
            Credentials {
                session_token: Some("tok"),
                ..KEY
            }
        );
        assert!(!shown.contains("wJalr") && !shown.contains("tok\""));
    }
}
