// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The ID token's checks (OpenID Connect Core 1.0 section 3.1.3.7): a compact JWS signed `RS256` or `ES256` under a
//! key of the issuer's key set, verified with aws-lc-rs (no `jsonwebtoken`, no ring), then its claims.
//!
//! **The signature.** The header's `alg` must be `RS256` or `ES256` (never `none`, never an HMAC: the client
//! secret is not a key here), with no `crit`. The key is one of the set whose type and curve fit the algorithm,
//! whose own `alg` (if any) is the same and, when the token names a `kid`, whose `kid` is that one. RSA keys are
//! 2048 to 8192 bits.
//!
//! **The claims.** `iss` equal to the issuer byte for byte; `aud` (a string or an array) holding the client id;
//! `azp`, when present, the client id, and required when `aud` names more than one audience; `exp` not passed and
//! `iat` and `nbf` not in the future, each with [`LEEWAY_SECONDS`]; a non-empty `sub`. The nonce is the callback's.
//!
//! **The token exchange** ([`verify_exchange_token`], ID2-1) shares the signature code and has its own claim
//! checks: `aud` is the organization's audience alone, `exp` and `iat` are required, `exp - iat` is at most a day and
//! `iat` is not before the rule or the service principal's last reactivation. [`unverified_issuer`] reads `iss`
//! before any check, only to choose the rules to try. [`parse_pasted_jwks`] is a Kubernetes rule's key set: strict
//! where [`parse_jwks`] is lenient.
//!
//! [`JoseError`]'s text names what failed, never the token.

use aws_lc_rs::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::oidc_sign_in::IdClaims;

/// The most bytes of an ID token.
pub const MAX_TOKEN_BYTES: usize = 16 * 1024;

/// The most keys of a key set that are kept.
pub const MAX_KEYS: usize = 64;

/// The clock skew allowed on `exp`, `iat` and `nbf`.
pub const LEEWAY_SECONDS: i64 = 60;

/// A signature algorithm an ID token may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alg {
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    Rs256,
    /// ECDSA on P-256 with SHA-256.
    Es256,
}

impl Alg {
    /// The algorithm named exactly `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "RS256" => Some(Self::Rs256),
            "ES256" => Some(Self::Es256),
            _ => None,
        }
    }
}

/// Why an ID token or a key set is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JoseError {
    /// Not a token or key set of the accepted form.
    #[error("{0}")]
    Malformed(&'static str),
    /// No key of the set fits the token (its `kid` or its algorithm); a fresher key set may have one.
    #[error("no key of the issuer's key set fits the token")]
    NoKey,
    /// A fitting key does not verify the signature.
    #[error("the signature does not verify")]
    BadSignature,
    /// A claim fails its check.
    #[error("the claim {0} is refused")]
    Claim(&'static str),
}

/// One verification key of a key set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jwk {
    /// `kid`, if given.
    pub kid: Option<String>,
    /// `alg`, if given: the key verifies only that one.
    pub alg: Option<Alg>,
    /// The key.
    pub material: Material,
}

/// A key's public material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Material {
    /// RSA: modulus and exponent, big-endian with no leading zero.
    Rsa {
        /// `n`.
        n: Vec<u8>,
        /// `e`.
        e: Vec<u8>,
    },
    /// P-256: the uncompressed point `04 || x || y`.
    P256(Vec<u8>),
}

impl Jwk {
    /// Whether this key may verify `alg`.
    #[must_use]
    pub fn fits(&self, alg: Alg) -> bool {
        self.alg.is_none_or(|own| own == alg)
            && matches!(
                (&self.material, alg),
                (Material::Rsa { .. }, Alg::Rs256) | (Material::P256(_), Alg::Es256)
            )
    }

    fn verifies(&self, alg: Alg, input: &[u8], sig: &[u8]) -> bool {
        match (&self.material, alg) {
            (Material::Rsa { n, e }, Alg::Rs256) => RsaPublicKeyComponents { n, e }
                .verify(&signature::RSA_PKCS1_2048_8192_SHA256, input, sig)
                .is_ok(),
            (Material::P256(point), Alg::Es256) => {
                UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                    .verify(input, sig)
                    .is_ok()
            }
            _ => false,
        }
    }
}

fn decode(text: &str) -> Result<Vec<u8>, JoseError> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| JoseError::Malformed("not base64url"))
}

fn object(bytes: &[u8], what: &'static str) -> Result<Map<String, Value>, JoseError> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(JoseError::Malformed(what)),
    }
}

fn text<'a>(map: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    map.get(name).and_then(Value::as_str)
}

/// Parses a JWK set document, keeping the keys this module verifies with. A key of another type or curve, with
/// `use` other than `sig`, `key_ops` without `verify`, another `alg` or malformed numbers is skipped, so one odd
/// key does not take the others down.
///
/// # Errors
/// [`JoseError::Malformed`] for a document that is not an object with a `keys` array, or with more than
/// [`MAX_KEYS`] keys.
pub fn parse_jwks(bytes: &[u8]) -> Result<Vec<Jwk>, JoseError> {
    let doc = object(bytes, "not a JWK set")?;
    let keys = doc
        .get("keys")
        .and_then(Value::as_array)
        .ok_or(JoseError::Malformed("not a JWK set"))?;
    if keys.len() > MAX_KEYS {
        return Err(JoseError::Malformed("too many keys"));
    }
    Ok(keys
        .iter()
        .filter_map(Value::as_object)
        .filter_map(jwk)
        .collect())
}

/// The most bytes of a pasted key set.
pub const MAX_PASTED_BYTES: usize = 16 * 1024;

/// The most keys of a pasted key set.
pub const MAX_PASTED_KEYS: usize = 10;

/// The members of a JWK that only a private or a symmetric key has.
const PRIVATE_MEMBERS: &[&str] = &["d", "p", "q", "dp", "dq", "qi", "oth", "k"];

/// Parses a key set pasted into a Kubernetes trust rule (the design's section 4): at most [`MAX_PASTED_BYTES`]
/// and [`MAX_PASTED_KEYS`], at least one key, and each one a public RS256 or ES256 signing key this module
/// verifies with. Unlike [`parse_jwks`], nothing is skipped: a private member or a key that cannot be used refuses
/// the whole text, so what is stored is what was meant.
///
/// # Errors
/// [`JoseError::Malformed`] naming the problem, never a key's material.
pub fn parse_pasted_jwks(bytes: &[u8]) -> Result<Vec<Jwk>, JoseError> {
    if bytes.len() > MAX_PASTED_BYTES {
        return Err(JoseError::Malformed("the key set is longer than 16 KiB"));
    }
    let doc = object(bytes, "not a JWK set")?;
    let keys = doc
        .get("keys")
        .and_then(Value::as_array)
        .ok_or(JoseError::Malformed("not a JWK set"))?;
    if keys.is_empty() {
        return Err(JoseError::Malformed("the key set has no key"));
    }
    if keys.len() > MAX_PASTED_KEYS {
        return Err(JoseError::Malformed("the key set has more than 10 keys"));
    }
    keys.iter()
        .map(|key| {
            let key = key
                .as_object()
                .ok_or(JoseError::Malformed("a key is not an object"))?;
            if PRIVATE_MEMBERS.iter().any(|m| key.contains_key(*m)) {
                return Err(JoseError::Malformed(
                    "a key has a private member: paste the public keys only",
                ));
            }
            jwk(key).filter(usable).ok_or(JoseError::Malformed(
                "a key is not a public RS256 or ES256 signing key the platform can use",
            ))
        })
        .collect()
}

/// A key the verifier can use, checked when it is pasted rather than at the first exchange: an odd RSA modulus of
/// 2048 to 8192 bits, the sizes the verifier accepts, with an odd exponent from 3 to below 2^33 (the verifier's
/// range); a P-256 point on the curve.
fn usable(key: &Jwk) -> bool {
    match &key.material {
        Material::Rsa { n, e } => {
            let modulus = n.first().is_some_and(|top| {
                let bits = n.len() * 8 - top.leading_zeros() as usize;
                (2048..=8192).contains(&bits)
            }) && n.last().is_some_and(|low| low & 1 == 1);
            let exponent = e.len() <= 5
                && e.iter().fold(0_u64, |v, b| (v << 8) | u64::from(*b)) >= 3
                && e.iter().fold(0_u64, |v, b| (v << 8) | u64::from(*b)) < 1 << 33
                && e.last().is_some_and(|low| low & 1 == 1);
            modulus && exponent
        }
        Material::P256(point) => p256::ecdsa::VerifyingKey::from_sec1_bytes(point).is_ok(),
    }
}

fn jwk(key: &Map<String, Value>) -> Option<Jwk> {
    if text(key, "use").is_some_and(|u| u != "sig") {
        return None;
    }
    if let Some(ops) = key.get("key_ops")
        && !ops
            .as_array()
            .is_some_and(|ops| ops.iter().any(|o| o.as_str() == Some("verify")))
    {
        return None;
    }
    let alg = match text(key, "alg") {
        None => None,
        Some(name) => Some(Alg::parse(name)?),
    };
    let field = |name: &str| text(key, name).and_then(|v| decode(v).ok());
    let material = match text(key, "kty")? {
        "RSA" => {
            let (n, e) = (strip_zeros(field("n")?), strip_zeros(field("e")?));
            if n.is_empty() || e.is_empty() {
                return None;
            }
            Material::Rsa { n, e }
        }
        "EC" if text(key, "crv") == Some("P-256") => {
            let (x, y) = (field("x")?, field("y")?);
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            let mut point = Vec::with_capacity(65);
            point.push(0x04);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            Material::P256(point)
        }
        _ => return None,
    };
    let jwk = Jwk {
        kid: text(key, "kid").map(str::to_owned),
        alg,
        material,
    };
    jwk.alg.is_none_or(|a| jwk.fits(a)).then_some(jwk)
}

fn strip_zeros(mut bytes: Vec<u8>) -> Vec<u8> {
    let first = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    bytes.drain(..first);
    bytes
}

/// What an ID token is checked against.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The issuer, compared byte for byte with `iss`.
    pub issuer: &'a str,
    /// The client id, which `aud` must hold.
    pub client_id: &'a str,
    /// Now.
    pub now: Timestamp,
}

/// Verifies `token`'s signature under one of `keys` and checks its claims.
///
/// # Errors
/// [`JoseError::Malformed`] for a token of another form or algorithm; [`JoseError::NoKey`] when no key fits (the
/// caller may fetch the key set again); [`JoseError::BadSignature`]; [`JoseError::Claim`] naming the claim.
pub fn verify_id_token(
    token: &str,
    keys: &[Jwk],
    expected: &Expected<'_>,
) -> Result<IdClaims, JoseError> {
    check_claims(&verified_claims(token, keys)?, expected)
}

/// The three parts of a compact JWS of at most [`MAX_TOKEN_BYTES`].
fn parts(token: &str) -> Result<(&str, &str, &str), JoseError> {
    if token.len() > MAX_TOKEN_BYTES {
        return Err(JoseError::Malformed("the token is too long"));
    }
    let mut parts = token.split('.');
    let (Some(head), Some(body), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(JoseError::Malformed("not a compact JWS"));
    };
    Ok((head, body, sig))
}

/// The signature check both entries share: the header, the key choice, the signature; then the claims as an
/// object, not yet checked.
fn verified_claims(token: &str, keys: &[Jwk]) -> Result<Map<String, Value>, JoseError> {
    let (head, body, sig) = parts(token)?;
    let header = object(&decode(head)?, "the JWS header is not an object")?;
    if header.contains_key("crit") {
        return Err(JoseError::Malformed("the JWS header has crit"));
    }
    let alg = text(&header, "alg")
        .and_then(Alg::parse)
        .ok_or(JoseError::Malformed("the algorithm is not RS256 or ES256"))?;
    let kid = text(&header, "kid");
    let signature = decode(sig)?;
    let input = &token.as_bytes()[..head.len() + 1 + body.len()];
    let mut fitting = keys
        .iter()
        .filter(|k| k.fits(alg) && kid.is_none_or(|kid| k.kid.as_deref() == Some(kid)))
        .peekable();
    if fitting.peek().is_none() {
        return Err(JoseError::NoKey);
    }
    if !fitting.any(|k| k.verifies(alg, input, &signature)) {
        return Err(JoseError::BadSignature);
    }
    object(&decode(body)?, "the token's claims are not an object")
}

/// The `iss` of a token not yet verified: used only to choose among stored trust rules (the token exchange's
/// step 2), never as a fact.
///
/// # Errors
/// [`JoseError::Malformed`] for a token of another form; [`JoseError::Claim`] for no string `iss`, or one
/// with a control character, which no issuer has and the database refuses.
pub fn unverified_issuer(token: &str) -> Result<String, JoseError> {
    let (_, body, _) = parts(token)?;
    let claims = object(&decode(body)?, "the token's claims are not an object")?;
    text(&claims, "iss")
        .filter(|issuer| !issuer.contains(char::is_control))
        .map(str::to_owned)
        .ok_or(JoseError::Claim("iss"))
}

/// The longest life of an exchanged token: `exp - iat` at most this.
pub const MAX_EXCHANGE_LIFETIME_SECONDS: i64 = 24 * 60 * 60;

/// What a subject token of the token exchange is checked against (the design's section 5 step 4).
#[derive(Debug, Clone, Copy)]
pub struct ExchangeExpected<'a> {
    /// The rule's issuer, compared byte for byte with `iss`.
    pub issuer: &'a str,
    /// The audience, `<external address>/org/<organization id>`: `aud` must be this string, or an array of exactly
    /// this one.
    pub audience: &'a str,
    /// Now.
    pub now: Timestamp,
    /// `iat` must not be before this, with no leeway: the later of the rule's making and the service principal's
    /// last reactivation.
    pub not_before: Timestamp,
}

/// Verifies a subject token of the token exchange under one rule's `keys` and checks its claims; the caller
/// then matches the rule's own claims against the answer.
///
/// Unlike [`verify_id_token`], `aud` must be the audience alone (a string, or an array of one), there is no `azp`,
/// nonce or `sub` check, `exp - iat` is at most [`MAX_EXCHANGE_LIFETIME_SECONDS`] and `iat` is not before
/// [`ExchangeExpected::not_before`].
///
/// # Errors
/// As [`verify_id_token`].
pub fn verify_exchange_token(
    token: &str,
    keys: &[Jwk],
    expected: &ExchangeExpected<'_>,
) -> Result<Map<String, Value>, JoseError> {
    let claims = verified_claims(token, keys)?;
    if text(&claims, "iss") != Some(expected.issuer) {
        return Err(JoseError::Claim("iss"));
    }
    let audience = match claims.get("aud") {
        Some(Value::String(one)) => Some(one.as_str()),
        Some(Value::Array(many)) if many.len() == 1 => many.first().and_then(Value::as_str),
        _ => None,
    };
    if audience != Some(expected.audience) {
        return Err(JoseError::Claim("aud"));
    }
    let (exp, iat) = times(&claims, expected.now)?;
    if exp.saturating_sub(iat) > MAX_EXCHANGE_LIFETIME_SECONDS {
        return Err(JoseError::Claim("exp"));
    }
    if iat < expected.not_before.as_second() {
        return Err(JoseError::Claim("iat"));
    }
    Ok(claims)
}

/// `exp` and `iat`, both required, and `nbf` if given, checked against `now` with [`LEEWAY_SECONDS`].
fn times(claims: &Map<String, Value>, now: Timestamp) -> Result<(i64, i64), JoseError> {
    let now = now.as_second();
    let seconds = |name: &'static str| -> Result<Option<i64>, JoseError> {
        match claims.get(name) {
            None => Ok(None),
            Some(v) => v.as_i64().map(Some).ok_or(JoseError::Claim(name)),
        }
    };
    let exp = seconds("exp")?.ok_or(JoseError::Claim("exp"))?;
    if now > exp.saturating_add(LEEWAY_SECONDS) {
        return Err(JoseError::Claim("exp"));
    }
    let iat = seconds("iat")?.ok_or(JoseError::Claim("iat"))?;
    if iat > now.saturating_add(LEEWAY_SECONDS) {
        return Err(JoseError::Claim("iat"));
    }
    if seconds("nbf")?.is_some_and(|nbf| nbf > now.saturating_add(LEEWAY_SECONDS)) {
        return Err(JoseError::Claim("nbf"));
    }
    Ok((exp, iat))
}

fn check_claims(
    claims: &Map<String, Value>,
    expected: &Expected<'_>,
) -> Result<IdClaims, JoseError> {
    let issuer = text(claims, "iss").ok_or(JoseError::Claim("iss"))?;
    if issuer != expected.issuer {
        return Err(JoseError::Claim("iss"));
    }
    let audiences: Vec<&str> = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
        _ => return Err(JoseError::Claim("aud")),
    };
    if !audiences.contains(&expected.client_id) {
        return Err(JoseError::Claim("aud"));
    }
    match claims.get("azp") {
        Some(azp) if azp.as_str() != Some(expected.client_id) => {
            return Err(JoseError::Claim("azp"));
        }
        None if audiences.len() > 1 => return Err(JoseError::Claim("azp")),
        _ => {}
    }
    times(claims, expected.now)?;
    let subject = text(claims, "sub")
        .filter(|s| !s.is_empty())
        .ok_or(JoseError::Claim("sub"))?;
    Ok(IdClaims {
        issuer: issuer.to_owned(),
        subject: subject.to_owned(),
        nonce: text(claims, "nonce").map(str::to_owned),
        email: text(claims, "email").map(str::to_owned),
        email_verified: claims.get("email_verified").and_then(Value::as_bool),
    })
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair as _};
    use serde_json::json;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const ISSUER: &str = "https://idp.example/realms/acme";
    const NOW: i64 = 1_800_000_000;

    fn b64(bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn expected() -> Result<Expected<'static>, jiff::Error> {
        Ok(Expected {
            issuer: ISSUER,
            client_id: "krishiv",
            now: Timestamp::from_second(NOW)?,
        })
    }

    fn claims() -> Value {
        json!({"iss": ISSUER, "aud": "krishiv", "sub": "u-1", "exp": NOW + 300, "iat": NOW - 5,
               "nonce": "n-1", "email": "asha@acme.example", "email_verified": true})
    }

    struct Ec {
        pair: EcdsaKeyPair,
    }

    impl Ec {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            Ok(Self {
                pair: EcdsaKeyPair::generate(&signature::ECDSA_P256_SHA256_FIXED_SIGNING)?,
            })
        }

        fn jwk(&self, kid: &str) -> Value {
            let point = self.pair.public_key().as_ref();
            json!({"kty": "EC", "crv": "P-256", "kid": kid, "use": "sig",
                   "x": b64(&point[1..33]), "y": b64(&point[33..65])})
        }

        fn sign(
            &self,
            header: &Value,
            claims: &Value,
        ) -> Result<String, Box<dyn std::error::Error>> {
            let input = format!(
                "{}.{}",
                b64(header.to_string().as_bytes()),
                b64(claims.to_string().as_bytes())
            );
            let sig = self.pair.sign(&SystemRandom::new(), input.as_bytes())?;
            Ok(format!("{input}.{}", b64(sig.as_ref())))
        }
    }

    fn keys(set: &Value) -> Result<Vec<Jwk>, JoseError> {
        parse_jwks(set.to_string().as_bytes())
    }

    #[test]
    fn an_es256_token_verifies_and_answers_its_claims() -> TestResult {
        let ec = Ec::new()?;
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        let token = ec.sign(&json!({"alg": "ES256", "kid": "k1"}), &claims())?;
        let got = verify_id_token(&token, &set, &expected()?)?;
        assert_eq!(got.subject, "u-1");
        assert_eq!(got.nonce.as_deref(), Some("n-1"));
        assert_eq!(got.email_verified, Some(true));
        // No kid: every fitting key is tried.
        let token = ec.sign(&json!({"alg": "ES256"}), &claims())?;
        assert!(verify_id_token(&token, &set, &expected()?).is_ok());
        Ok(())
    }

    /// One DER element at the start of `der`: its tag, its content and the rest.
    fn tlv(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = der.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (len, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            let count = usize::from(first & 0x7f);
            let (bytes, rest) = (rest.get(..count)?, rest.get(count..)?);
            (
                bytes.iter().fold(0usize, |n, b| (n << 8) | usize::from(*b)),
                rest,
            )
        };
        Some((tag, rest.get(..len)?, rest.get(len..)?))
    }

    /// `n` and `e` of a PKCS#1 `RSAPublicKey`.
    fn pkcs1(der: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let (0x30, seq, _) = tlv(der)? else {
            return None;
        };
        let (0x02, n, rest) = tlv(seq)? else {
            return None;
        };
        let (0x02, e, _) = tlv(rest)? else {
            return None;
        };
        Some((n.to_vec(), e.to_vec()))
    }

    #[test]
    fn an_rs256_token_verifies() -> TestResult {
        let pair = aws_lc_rs::rsa::KeyPair::generate(KeySize::Rsa2048)?;
        let (n, e) = pkcs1(pair.public_key().as_ref()).ok_or("an RSA public key")?;
        let set = keys(&json!({"keys": [{"kty": "RSA", "kid": "r1", "alg": "RS256",
                                         "n": b64(&n), "e": b64(&e)}]}))?;
        let input = format!(
            "{}.{}",
            b64(json!({"alg": "RS256", "kid": "r1"}).to_string().as_bytes()),
            b64(claims().to_string().as_bytes())
        );
        let mut sig = vec![0; pair.public_modulus_len()];
        pair.sign(
            &signature::RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            input.as_bytes(),
            &mut sig,
        )?;
        let token = format!("{input}.{}", b64(&sig));
        assert_eq!(verify_id_token(&token, &set, &expected()?)?.subject, "u-1");
        // The RSA key does not verify an ES256 header.
        let swapped = token.replacen(
            &b64(json!({"alg": "RS256", "kid": "r1"}).to_string().as_bytes()),
            &b64(json!({"alg": "ES256", "kid": "r1"}).to_string().as_bytes()),
            1,
        );
        assert_eq!(
            verify_id_token(&swapped, &set, &expected()?),
            Err(JoseError::NoKey)
        );
        Ok(())
    }

    #[test]
    fn the_signature_and_the_key_choice_are_checked() -> TestResult {
        let (ec, other) = (Ec::new()?, Ec::new()?);
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        let forged = other.sign(&json!({"alg": "ES256", "kid": "k1"}), &claims())?;
        assert_eq!(
            verify_id_token(&forged, &set, &expected()?),
            Err(JoseError::BadSignature)
        );
        let unknown = ec.sign(&json!({"alg": "ES256", "kid": "k2"}), &claims())?;
        assert_eq!(
            verify_id_token(&unknown, &set, &expected()?),
            Err(JoseError::NoKey)
        );
        for header in [
            json!({"alg": "none"}),
            json!({"alg": "HS256"}),
            json!({"alg": "ES256", "crit": ["x"]}),
        ] {
            let token = ec.sign(&header, &claims())?;
            assert!(
                matches!(
                    verify_id_token(&token, &set, &expected()?),
                    Err(JoseError::Malformed(_))
                ),
                "{header}"
            );
        }
        let token = ec.sign(&json!({"alg": "ES256"}), &claims())?;
        let mut changed = claims();
        changed["sub"] = json!("u-2");
        let (head, _) = token.split_once('.').ok_or("a token")?;
        let (_, sig) = token.rsplit_once('.').ok_or("a token")?;
        let tampered = format!("{head}.{}.{sig}", b64(changed.to_string().as_bytes()));
        assert_eq!(
            verify_id_token(&tampered, &set, &expected()?),
            Err(JoseError::BadSignature)
        );
        assert!(matches!(
            verify_id_token("a.b", &set, &expected()?),
            Err(JoseError::Malformed(_))
        ));
        Ok(())
    }

    #[test]
    fn each_claim_is_checked() -> TestResult {
        let ec = Ec::new()?;
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        let cases: [(&str, Value, Option<&str>); 13] = [
            ("iss", json!(format!("{ISSUER}/")), Some("iss")),
            ("aud", json!("someone-else"), Some("aud")),
            ("aud", json!(["krishiv", "other"]), Some("azp")),
            ("exp", json!(NOW - LEEWAY_SECONDS - 1), Some("exp")),
            ("exp", json!(NOW - LEEWAY_SECONDS), None),
            ("exp", json!("soon"), Some("exp")),
            ("iat", json!(NOW + LEEWAY_SECONDS + 1), Some("iat")),
            ("iat", json!(NOW + LEEWAY_SECONDS), None),
            ("nbf", json!(NOW + LEEWAY_SECONDS + 1), Some("nbf")),
            ("sub", json!(""), Some("sub")),
            ("sub", json!(7), Some("sub")),
            ("azp", json!("other"), Some("azp")),
            ("azp", json!("krishiv"), None),
        ];
        for (name, value, refused) in cases {
            let mut c = claims();
            c[name] = value.clone();
            let token = ec.sign(&json!({"alg": "ES256"}), &c)?;
            let got = verify_id_token(&token, &set, &expected()?);
            match refused {
                Some(claim) => assert_eq!(got, Err(JoseError::Claim(claim)), "{name} = {value}"),
                None => assert!(got.is_ok(), "{name} = {value}: {got:?}"),
            }
        }
        let mut both = claims();
        both["aud"] = json!(["other", "krishiv"]);
        both["azp"] = json!("krishiv");
        let token = ec.sign(&json!({"alg": "ES256"}), &both)?;
        assert!(verify_id_token(&token, &set, &expected()?).is_ok());
        for missing in ["iss", "aud", "exp", "iat", "sub"] {
            let mut c = claims();
            c.as_object_mut().ok_or("an object")?.remove(missing);
            let token = ec.sign(&json!({"alg": "ES256"}), &c)?;
            assert_eq!(
                verify_id_token(&token, &set, &expected()?),
                Err(JoseError::Claim(missing))
            );
        }
        Ok(())
    }

    #[test]
    fn odd_keys_are_skipped() -> TestResult {
        let ec = Ec::new()?;
        let mut enc = ec.jwk("enc");
        enc["use"] = json!("enc");
        let mut wrong_alg = ec.jwk("rs");
        wrong_alg["alg"] = json!("RS256");
        let mut sign_only = ec.jwk("ops");
        sign_only["key_ops"] = json!(["sign"]);
        let mut short = ec.jwk("short");
        short["x"] = json!(b64(&[1; 31]));
        let set = keys(&json!({"keys": [
            enc, wrong_alg, sign_only, short,
            {"kty": "oct", "k": "AAAA"}, {"kty": "EC", "crv": "P-384", "x": "AA", "y": "AA"}, "text",
            ec.jwk("good"),
        ]}))?;
        assert_eq!(set.len(), 1);
        assert_eq!(set[0].kid.as_deref(), Some("good"));
        assert!(parse_jwks(b"[]").is_err());
        let many = json!({"keys": vec![ec.jwk("k"); MAX_KEYS + 1]});
        assert!(parse_jwks(many.to_string().as_bytes()).is_err());
        Ok(())
    }

    const AUDIENCE: &str = "https://platform.example/org/0193e7a2-0000-7000-8000-000000000001";

    fn exchange() -> Result<ExchangeExpected<'static>, jiff::Error> {
        Ok(ExchangeExpected {
            issuer: ISSUER,
            audience: AUDIENCE,
            now: Timestamp::from_second(NOW)?,
            not_before: Timestamp::from_second(NOW - 3600)?,
        })
    }

    fn subject() -> Value {
        json!({"iss": ISSUER, "aud": AUDIENCE, "sub": "system:serviceaccount:ci:deploy",
               "exp": NOW + 300, "iat": NOW - 5})
    }

    #[test]
    fn an_exchange_token_verifies_and_answers_its_claims() -> TestResult {
        let ec = Ec::new()?;
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        let token = ec.sign(&json!({"alg": "ES256", "kid": "k1"}), &subject())?;
        let got = verify_exchange_token(&token, &set, &exchange()?)?;
        assert_eq!(
            got.get("sub"),
            Some(&json!("system:serviceaccount:ci:deploy"))
        );
        assert_eq!(unverified_issuer(&token)?, ISSUER);
        // The sign-in's entry does not take it: its audience is not the client id.
        assert_eq!(
            verify_id_token(&token, &set, &expected()?),
            Err(JoseError::Claim("aud"))
        );
        Ok(())
    }

    #[test]
    fn the_exchange_checks_each_claim() -> TestResult {
        let ec = Ec::new()?;
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        let other_org = AUDIENCE.replace("0001", "0002");
        let cases: [(&str, Value, Option<&str>); 16] = [
            ("iss", json!(format!("{ISSUER}/")), Some("iss")),
            ("aud", json!(other_org), Some("aud")),
            ("aud", json!([AUDIENCE]), None),
            (
                "aud",
                json!([AUDIENCE, "https://other.example"]),
                Some("aud"),
            ),
            ("aud", json!([AUDIENCE, AUDIENCE]), Some("aud")),
            ("aud", json!([]), Some("aud")),
            // GitHub's default audience is the owner's address.
            ("aud", json!("https://github.com/acme"), Some("aud")),
            ("exp", json!(NOW - LEEWAY_SECONDS - 1), Some("exp")),
            ("exp", json!(NOW - LEEWAY_SECONDS), None),
            ("iat", json!(NOW + LEEWAY_SECONDS + 1), Some("iat")),
            ("nbf", json!(NOW + LEEWAY_SECONDS + 1), Some("nbf")),
            // Over a day between `iat` and `exp`.
            (
                "exp",
                json!(NOW - 5 + MAX_EXCHANGE_LIFETIME_SECONDS + 1),
                Some("exp"),
            ),
            ("exp", json!(NOW - 5 + MAX_EXCHANGE_LIFETIME_SECONDS), None),
            // Before the rule or the last reactivation, with no leeway.
            ("iat", json!(NOW - 3600 - 1), Some("iat")),
            ("iat", json!(NOW - 3600), None),
            ("iat", json!(1.5), Some("iat")),
        ];
        for (name, value, refused) in cases {
            let mut c = subject();
            c[name] = value.clone();
            let token = ec.sign(&json!({"alg": "ES256"}), &c)?;
            let got = verify_exchange_token(&token, &set, &exchange()?);
            match refused {
                Some(claim) => assert_eq!(got, Err(JoseError::Claim(claim)), "{name} = {value}"),
                None => assert!(got.is_ok(), "{name} = {value}: {got:?}"),
            }
        }
        // No `iat`; an old Kubernetes secret token, which has no `exp`; no `iss`, no `aud`.
        for missing in ["iat", "exp", "iss", "aud"] {
            let mut c = subject();
            c.as_object_mut().ok_or("an object")?.remove(missing);
            let token = ec.sign(&json!({"alg": "ES256"}), &c)?;
            assert_eq!(
                verify_exchange_token(&token, &set, &exchange()?),
                Err(JoseError::Claim(missing)),
                "{missing}"
            );
        }
        // `sub` is the rule's to match, not the verifier's.
        let mut c = subject();
        c.as_object_mut().ok_or("an object")?.remove("sub");
        let token = ec.sign(&json!({"alg": "ES256"}), &c)?;
        assert!(verify_exchange_token(&token, &set, &exchange()?).is_ok());
        Ok(())
    }

    #[test]
    fn the_exchange_refuses_none_hmac_and_other_keys() -> TestResult {
        let (ec, other) = (Ec::new()?, Ec::new()?);
        let set = keys(&json!({"keys": [ec.jwk("k1")]}))?;
        for header in [json!({"alg": "none"}), json!({"alg": "HS256"})] {
            let token = ec.sign(&header, &subject())?;
            assert!(
                matches!(
                    verify_exchange_token(&token, &set, &exchange()?),
                    Err(JoseError::Malformed(_))
                ),
                "{header}"
            );
        }
        let unsigned = format!(
            "{}.{}.",
            b64(json!({"alg": "none"}).to_string().as_bytes()),
            b64(subject().to_string().as_bytes())
        );
        assert!(matches!(
            verify_exchange_token(&unsigned, &set, &exchange()?),
            Err(JoseError::Malformed(_))
        ));
        let forged = other.sign(&json!({"alg": "ES256"}), &subject())?;
        assert_eq!(
            verify_exchange_token(&forged, &set, &exchange()?),
            Err(JoseError::BadSignature)
        );
        // The issuer is read before any check, and the token is still refused after.
        assert_eq!(unverified_issuer(&forged)?, ISSUER);
        assert!(unverified_issuer("a.b").is_err());
        let no_iss = ec.sign(&json!({"alg": "ES256"}), &json!({"iss": 7}))?;
        assert_eq!(unverified_issuer(&no_iss), Err(JoseError::Claim("iss")));
        let nul = ec.sign(&json!({"alg": "ES256"}), &json!({"iss": "https://a\u{0}"}))?;
        assert_eq!(unverified_issuer(&nul), Err(JoseError::Claim("iss")));
        assert!(unverified_issuer(&"a".repeat(MAX_TOKEN_BYTES + 1)).is_err());
        Ok(())
    }

    /// A fresh RSA public key as a JWK.
    fn rsa_jwk(bits: KeySize) -> Result<Value, Box<dyn std::error::Error>> {
        let pair = aws_lc_rs::rsa::KeyPair::generate(bits)?;
        let (n, e) = pkcs1(pair.public_key().as_ref()).ok_or("an RSA public key")?;
        Ok(
            json!({"kty": "RSA", "kid": "r1", "use": "sig", "alg": "RS256", "n": b64(&n), "e": b64(&e)}),
        )
    }

    #[test]
    fn pasted_keys_are_public_signing_keys_or_nothing() -> TestResult {
        let ec = Ec::new()?;
        let pasted = |set: &Value| parse_pasted_jwks(set.to_string().as_bytes());
        let got = pasted(&json!({"keys": [ec.jwk("k1"), rsa_jwk(KeySize::Rsa2048)?]}))?;
        assert_eq!(got.len(), 2);
        // A private member anywhere refuses the whole text.
        for member in PRIVATE_MEMBERS {
            let mut private = ec.jwk("k2");
            private[*member] = json!("AAAA");
            assert!(
                pasted(&json!({"keys": [ec.jwk("k1"), private]})).is_err(),
                "{member}"
            );
        }
        // One usable key and one that is not.
        let mut enc = ec.jwk("k2");
        enc["use"] = json!("enc");
        let mut short = ec.jwk("k3");
        short["x"] = json!(b64(&[1; 31]));
        let small = {
            let mut key = rsa_jwk(KeySize::Rsa2048)?;
            key["n"] = json!(b64(&[0x7f; 256]));
            key
        };
        // A point off the curve, an even modulus, even or out-of-range exponents.
        let mut off = ec.jwk("k4");
        off["y"] = json!(b64(&[1; 32]));
        let rsa_with =
            |member: &str, value: Vec<u8>| -> Result<Value, Box<dyn std::error::Error>> {
                let mut key = rsa_jwk(KeySize::Rsa2048)?;
                key[member] = json!(b64(&value));
                Ok(key)
            };
        let even_n = rsa_with("n", [vec![0xc0], vec![0xff; 254], vec![0xfe]].concat())?;
        for bad in [
            enc,
            short,
            small,
            off,
            even_n,
            rsa_with("e", vec![1])?,
            rsa_with("e", vec![1, 0, 0])?,
            rsa_with("e", vec![2, 0, 0, 0, 1])?,
            rsa_with("e", vec![1, 0, 0, 0, 0, 1])?,
            json!({"kty": "EC", "crv": "P-384", "x": "AA", "y": "AA"}),
            json!({"kty": "RSA", "alg": "PS256", "n": "AQAB", "e": "AQAB"}),
            json!("text"),
        ] {
            assert!(
                pasted(&json!({"keys": [ec.jwk("k1"), bad.clone()]})).is_err(),
                "{bad}"
            );
        }
        assert!(pasted(&json!({"keys": []})).is_err());
        assert!(pasted(&json!([ec.jwk("k1")])).is_err());
        assert!(pasted(&json!({"keys": vec![ec.jwk("k"); MAX_PASTED_KEYS]})).is_ok());
        assert!(pasted(&json!({"keys": vec![ec.jwk("k"); MAX_PASTED_KEYS + 1]})).is_err());
        let mut long = json!({"keys": [ec.jwk("k1")]});
        long["padding"] = json!("x".repeat(MAX_PASTED_BYTES));
        assert!(pasted(&long).is_err());
        // The error names the problem, not the key.
        let Err(JoseError::Malformed(problem)) =
            pasted(&json!({"keys": [{"kty": "oct", "k": "c2VjcmV0"}]}))
        else {
            return Err("a refusal".into());
        };
        assert!(!problem.contains("c2VjcmV0"));
        Ok(())
    }
}
