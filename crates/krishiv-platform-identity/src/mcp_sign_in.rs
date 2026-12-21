// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sign-in of an MCP client, store side: OAuth 2.1's authorization code with PKCE. The routes are in
//! [`crate::mcp_routes`]; the token's mint is not here yet.
//!
//! - [`register`]: a client names itself and its redirect addresses, which must be loopback ones ([`loopback`]).
//!   Nothing about it is verified, so a person consents **every time**.
//! - [`issue_code`]: after the consent, a code good [`CODE_SECONDS`] and once.
//! - [`redeem_code`] and [`refresh`]: each spends its secret and answers a [`Grant`] with a new refresh token. A secret
//!   that comes a second time may have been stolen, so it ends the consent.
//!
//! One `oauth_consents` row is one consent, and the refresh tokens and the `mcp_token_ids` rows of the access tokens
//! reference it with `ON DELETE CASCADE`. To end a consent is to delete its row ([`end_all`] for all of a person's).
//! Every spend locks that row first, so a spend and an end are ordered: nothing can be added to a consent that ended.
//!
//! **The caller commits a refusal too**: it may have ended the consent, and rolling back would keep the thief's tokens
//! alive. Every refusal of a code or a token is one answer to the client (`invalid_grant`).

use std::net::IpAddr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_types::Secret;
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use url::{Host, Url};
use uuid::Uuid;

use crate::credential::CredentialError;
use crate::opaque;

/// A code's prefix.
pub const CODE_PREFIX: &str = "kmcc";

/// A refresh token's prefix.
pub const REFRESH_PREFIX: &str = "kmcr";

/// How long a code is good.
pub const CODE_SECONDS: u32 = 60;

/// How long a consent lasts without the browser, over all its refreshes.
pub const CONSENT_SECONDS: u32 = 30 * 24 * 60 * 60;

/// How long a client nobody consented to is kept.
const UNUSED_CLIENT_SECONDS: f64 = 86_400.0;

/// The most redirect addresses of one client.
pub const MAX_REDIRECTS: usize = 8;
/// The longest redirect address.
const REDIRECT_BYTES: usize = 2048;

const CODE_DOMAIN: &[u8] = b"krishiv.mcp_code.v1\0";
const REFRESH_DOMAIN: &[u8] = b"krishiv.mcp_refresh.v1\0";

/// Whether `text` is an address a self-registered client may be answered at: `http`, a loopback IP address or
/// `localhost`, and no user, password or fragment.
#[must_use]
pub fn loopback(text: &str) -> bool {
    text.len() <= REDIRECT_BYTES
        && Url::parse(text).is_ok_and(|url| {
            let local = match url.host() {
                Some(Host::Ipv4(ip)) => IpAddr::from(ip).is_loopback(),
                Some(Host::Ipv6(ip)) => IpAddr::from(ip).is_loopback(),
                Some(Host::Domain(name)) => name == "localhost",
                None => false,
            };
            local
                && url.scheme() == "http"
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

/// Whether `asked` is one of a client's `registered` addresses: equal in everything but the port, which a program on
/// the same machine chooses at each start (RFC 8252 section 7.3).
#[must_use]
pub fn redirect_allowed(registered: &[String], asked: &str) -> bool {
    let without_port = |text: &str| {
        let mut url = Url::parse(text).ok()?;
        url.set_port(None).ok()?;
        Some(url)
    };
    loopback(asked)
        && without_port(asked).is_some_and(|asked| {
            registered
                .iter()
                .any(|one| without_port(one).as_ref() == Some(&asked))
        })
}

/// Whether `text` has the form of an `S256` challenge: 32 bytes in base64url without padding.
#[must_use]
pub fn is_challenge(text: &str) -> bool {
    text.len() == 43
        && URL_SAFE_NO_PAD
            .decode(text)
            .is_ok_and(|bytes| bytes.len() == 32)
}

/// Whether `verifier` (RFC 7636: 43 to 128 unreserved characters) is the one `challenge` was made from.
#[must_use]
pub fn proves(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        && URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == challenge
}

fn hash(domain: &[u8], text: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update(text.as_bytes());
    digest.finalize().into()
}

/// A registered client.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Client {
    /// Its id.
    pub id: Uuid,
    /// Its name, as it states it.
    pub name: String,
    /// Where it may be answered.
    pub redirect_uris: Vec<String>,
}

/// Registers a client and removes those nobody consented to in a day. `None`: the name is empty or too long, or an
/// address is not [`loopback`], or there are none or more than [`MAX_REDIRECTS`].
///
/// # Errors
/// A database refusal.
pub async fn register(
    conn: &mut PgConnection,
    org_id: Uuid,
    name: &str,
    redirect_uris: &[String],
    address: Option<&str>,
) -> Result<Option<Client>, sqlx::Error> {
    let Some(name) = crate::device::client_name(name) else {
        return Ok(None);
    };
    if !(1..=MAX_REDIRECTS).contains(&redirect_uris.len())
        || !redirect_uris.iter().all(|uri| loopback(uri))
    {
        return Ok(None);
    }
    sqlx::query(
        "DELETE FROM oauth_clients WHERE org_id = $1 AND consented_at IS NULL \
         AND registered_at < clock_timestamp() - make_interval(secs => $2)",
    )
    .bind(org_id)
    .bind(UNUSED_CLIENT_SECONDS)
    .execute(&mut *conn)
    .await?;
    sqlx::query_as(
        "INSERT INTO oauth_clients (org_id, id, name, redirect_uris, address) VALUES ($1, $2, $3, $4, $5) \
         RETURNING id, name, redirect_uris",
    )
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(name)
    .bind(redirect_uris)
    .bind(address)
    .fetch_one(&mut *conn)
    .await
    .map(Some)
}

/// The client `id`.
///
/// # Errors
/// A database refusal.
pub async fn client(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> Result<Option<Client>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, name, redirect_uris FROM oauth_clients WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// What a person consented to. The route has checked the client, its redirect address, the challenge's form and that
/// the person may use the workspace.
#[derive(Debug, Clone, Copy)]
pub struct Consent<'a> {
    /// The client.
    pub client: Uuid,
    /// The address the code goes to.
    pub redirect_uri: &'a str,
    /// The client's `S256` challenge.
    pub challenge: &'a str,
    /// The workspace.
    pub workspace: Uuid,
    /// The person.
    pub principal: Uuid,
    /// The live session the person consented in.
    pub session: Uuid,
}

/// Records a consent and makes its code. `None`: the session has ended, or the client is gone.
///
/// The session's row is locked `FOR SHARE` until the caller's transaction ends. Sign out everywhere
/// ([`crate::session::end_all`]) deletes that row before it ends the person's consents, so a consent racing a sign-out
/// is either ended by it or not made.
///
/// # Errors
/// No random bytes, or a database refusal.
pub async fn issue_code(
    conn: &mut PgConnection,
    org_id: Uuid,
    consent: &Consent<'_>,
) -> Result<Option<Secret>, CredentialError> {
    let live: Option<(i32,)> = sqlx::query_as(
        "SELECT 1 FROM sessions \
         WHERE org_id = $1 AND id = $2 AND principal_id = $3 AND expires_at > clock_timestamp() \
         FOR SHARE",
    )
    .bind(org_id)
    .bind(consent.session)
    .bind(consent.principal)
    .fetch_optional(&mut *conn)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    let known = sqlx::query(
        "UPDATE oauth_clients SET consented_at = coalesce(consented_at, clock_timestamp()) \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(consent.client)
    .execute(&mut *conn)
    .await?;
    if known.rows_affected() == 0 {
        return Ok(None);
    }
    let code = opaque::generate(CODE_PREFIX, org_id)?;
    sqlx::query(
        "INSERT INTO oauth_consents (org_id, id, client_id, workspace_id, principal_id, redirect_uri, challenge, \
                                     code_hash, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp() + make_interval(secs => $9))",
    )
    .bind(org_id)
    .bind(Uuid::new_v4())
    .bind(consent.client)
    .bind(consent.workspace)
    .bind(consent.principal)
    .bind(consent.redirect_uri)
    .bind(consent.challenge)
    .bind(hash(CODE_DOMAIN, code.expose()).as_slice())
    .bind(f64::from(CODE_SECONDS))
    .execute(&mut *conn)
    .await?;
    Ok(Some(code))
}

/// For whom an access token is minted. Whether the person may still use the workspace is the caller's check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Grant {
    /// The workspace.
    pub workspace_id: Uuid,
    /// The person.
    pub principal_id: Uuid,
    /// The client.
    pub client_id: Uuid,
    /// The consent, for the `mcp_token_ids` row.
    pub consent_id: Uuid,
}

/// How a code or a refresh token was spent.
#[derive(Debug)]
pub enum Spent {
    /// It was good.
    Good {
        /// For whom.
        grant: Grant,
        /// The next refresh token.
        refresh: Secret,
    },
    /// Unknown, expired, another client's or another workspace's, or the proof is wrong. A code that came with a wrong
    /// proof or address is ended.
    Refused,
    /// It had been used: its consent, whose grant this is, is ended.
    Reused(Grant),
}

/// The organization of a code or a refresh token, from its text alone.
#[must_use]
pub fn org_of(prefix: &str, text: &str) -> Option<Uuid> {
    opaque::split(prefix, text).map(|(org, _)| org)
}

#[derive(sqlx::FromRow)]
struct CodeRow {
    #[sqlx(flatten)]
    grant: Grant,
    redirect_uri: String,
    challenge: String,
    spent: bool,
    live: bool,
}

/// Spends `code` for `client` in a transaction of `workspace`. `redirect_uri` and `verifier` are the request's.
///
/// # Errors
/// No random bytes, or a database refusal.
pub async fn redeem_code(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
    client: Uuid,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<Spent, CredentialError> {
    // The lock makes a second redeemer wait, and then see the first one's `redeemed_at`.
    let row: Option<CodeRow> = sqlx::query_as(
        "SELECT c.workspace_id, c.principal_id, c.client_id, c.id AS consent_id, c.redirect_uri, c.challenge, \
                c.redeemed_at IS NOT NULL AS spent, \
                c.expires_at > clock_timestamp() AND p.state = 'active' AS live \
         FROM oauth_consents c JOIN principals p ON p.org_id = c.org_id AND p.id = c.principal_id \
         WHERE c.org_id = $1 AND c.code_hash = $2 AND c.client_id = $3 AND c.workspace_id = $4 \
         FOR UPDATE OF c",
    )
    .bind(org_id)
    .bind(hash(CODE_DOMAIN, code).as_slice())
    .bind(client)
    .bind(workspace)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(Spent::Refused);
    };
    let consent = row.grant.consent_id;
    if row.spent {
        end(conn, org_id, consent).await?;
        return Ok(Spent::Reused(row.grant));
    }
    if !row.live || row.redirect_uri != redirect_uri || !proves(verifier, &row.challenge) {
        end(conn, org_id, consent).await?;
        return Ok(Spent::Refused);
    }
    sqlx::query(
        "UPDATE oauth_consents SET redeemed_at = clock_timestamp(), \
                                   expires_at = clock_timestamp() + make_interval(secs => $3) \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(consent)
    .bind(f64::from(CONSENT_SECONDS))
    .execute(&mut *conn)
    .await?;
    Ok(Spent::Good {
        grant: row.grant,
        refresh: new_refresh(conn, org_id, consent).await?,
    })
}

#[derive(sqlx::FromRow)]
struct RefreshRow {
    #[sqlx(flatten)]
    grant: Grant,
    spent: bool,
    live: bool,
}

/// Spends the refresh token `text` of `client` in a transaction of `workspace`. The consent's end does not move.
///
/// # Errors
/// No random bytes, or a database refusal.
pub async fn refresh(
    conn: &mut PgConnection,
    org_id: Uuid,
    workspace: Uuid,
    client: Uuid,
    text: &str,
) -> Result<Spent, CredentialError> {
    let hashed = hash(REFRESH_DOMAIN, text);
    // The consent first, as an end locks them. Both, because a waiter re-reads only the rows it locks, and it must see
    // the other spender's `used_at`.
    let row: Option<RefreshRow> = sqlx::query_as(
        "SELECT c.workspace_id, c.principal_id, c.client_id, c.id AS consent_id, t.used_at IS NOT NULL AS spent, \
                c.expires_at > clock_timestamp() AND p.state = 'active' AS live \
         FROM oauth_consents c \
         JOIN oauth_refresh_tokens t ON t.org_id = c.org_id AND t.consent_id = c.id \
         JOIN principals p ON p.org_id = c.org_id AND p.id = c.principal_id \
         WHERE c.org_id = $1 AND t.token_hash = $2 AND c.client_id = $3 AND c.workspace_id = $4 \
         FOR UPDATE OF c, t",
    )
    .bind(org_id)
    .bind(hashed.as_slice())
    .bind(client)
    .bind(workspace)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(Spent::Refused);
    };
    let consent = row.grant.consent_id;
    if row.spent {
        end(conn, org_id, consent).await?;
        return Ok(Spent::Reused(row.grant));
    }
    if !row.live {
        return Ok(Spent::Refused);
    }
    sqlx::query(
        "UPDATE oauth_refresh_tokens SET used_at = clock_timestamp() WHERE org_id = $1 AND token_hash = $2",
    )
    .bind(org_id)
    .bind(hashed.as_slice())
    .execute(&mut *conn)
    .await?;
    Ok(Spent::Good {
        grant: row.grant,
        refresh: new_refresh(conn, org_id, consent).await?,
    })
}

async fn new_refresh(
    conn: &mut PgConnection,
    org_id: Uuid,
    consent: Uuid,
) -> Result<Secret, CredentialError> {
    let text = opaque::generate(REFRESH_PREFIX, org_id)?;
    sqlx::query(
        "INSERT INTO oauth_refresh_tokens (org_id, token_hash, consent_id) VALUES ($1, $2, $3)",
    )
    .bind(org_id)
    .bind(hash(REFRESH_DOMAIN, text.expose()).as_slice())
    .bind(consent)
    .execute(&mut *conn)
    .await?;
    Ok(text)
}

/// Ends one consent, and its tokens with it.
async fn end(conn: &mut PgConnection, org_id: Uuid, consent: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM oauth_consents WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(consent)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Ends every consent of a person, and their tokens with them, in every workspace.
///
/// # Errors
/// A database refusal.
pub async fn end_all(
    conn: &mut PgConnection,
    org_id: Uuid,
    principal_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM oauth_consents WHERE org_id = $1 AND principal_id = $2")
        .bind(org_id)
        .bind(principal_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loopback_address_is_answered() {
        for good in [
            "http://127.0.0.1:3118/callback",
            "http://localhost/callback",
            "http://[::1]:9/cb",
        ] {
            assert!(loopback(good), "{good}");
        }
        for bad in [
            "https://example.com/callback",
            "http://localhost.example.com/cb",
            "http://127.0.0.1@example.com/cb",
            "http://user@127.0.0.1/cb",
            "http://127.0.0.1/cb#x",
            "myapp://callback",
            "http://10.0.0.1/cb",
            "",
        ] {
            assert!(!loopback(bad), "{bad}");
        }
    }

    #[test]
    fn a_redirect_may_differ_in_its_port_only() {
        let registered = ["http://127.0.0.1:1/callback".to_owned()];
        assert!(redirect_allowed(
            &registered,
            "http://127.0.0.1:50123/callback"
        ));
        for other in [
            "http://127.0.0.1:1/callback/x",
            "http://127.0.0.1:1/callback?x=1",
            "http://localhost:1/callback",
            "http://[::1]:1/callback",
            "https://127.0.0.1:1/callback",
        ] {
            assert!(!redirect_allowed(&registered, other), "{other}");
        }
    }

    #[test]
    fn the_proof_is_rfc_7636s() {
        // RFC 7636, appendix B.
        let (verifier, challenge) = (
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
        );
        assert!(is_challenge(challenge));
        assert!(proves(verifier, challenge));
        assert!(!proves(challenge, challenge), "the `plain` method");
        assert!(!proves("short", challenge));
        assert!(!is_challenge(verifier.trim_end_matches('k')));
    }
}
