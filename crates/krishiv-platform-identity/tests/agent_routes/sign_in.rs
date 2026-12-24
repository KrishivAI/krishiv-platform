// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An agent signs in to a workspace's MCP address with one of its credentials (`POST /auth/mcp-token`,
//! `grant_type=client_credentials`): what it gets, what is refused, and what ends its tokens.

use std::time::SystemTime;

use krishiv_platform_identity::signer::{McpClaims, Signer};
use krishiv_platform_identity::verifier::PlatformKeys;
use url::form_urlencoded;

use super::*;

const TOKEN: &str = "/api/v1/auth/mcp-token";

/// A credential as its creation showed it.
struct Credential {
    id: String,
    secret: String,
    uri: String,
}

fn resource(ws: Uuid) -> String {
    format!("{CONSOLE}/w/{}/mcp", WorkspaceId::from_uuid(ws))
}

fn refused(answer: &(StatusCode, Value)) -> (u16, Option<&str>) {
    (
        answer.0.as_u16(),
        answer.1.get("error").and_then(Value::as_str),
    )
}

const NOT_GOOD: (u16, Option<&str>) = (400, Some("invalid_grant"));

impl World {
    /// Gives the server a signing key; what verifies its tokens.
    fn load_signer(&self) -> Result<PlatformKeys, Box<dyn Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("krishiv-mcp-keys-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let made = Signer::load_or_create(&dir, SystemTime::now());
        std::fs::remove_dir_all(&dir)?;
        let (signer, _) = made?;
        let keys = PlatformKeys::new();
        keys.replace([(signer.kid().to_owned(), signer.public_key().to_vec())]);
        self.signer.put(Arc::new(signer));
        Ok(keys)
    }

    /// A new credential of `agent`, made by Asha.
    async fn credential(&self, agent: &Made) -> Result<Credential, Box<dyn Error>> {
        let admin = self.session(self.asha).await?;
        let uri = format!("{}/credentials", agent.uri);
        let made = self
            .call(&admin, "POST", &uri, None, Some(json!({})))
            .await?;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let id = made.body["client_id"].as_str().ok_or("an id")?.to_owned();
        Ok(Credential {
            uri: format!("{uri}/{id}"),
            secret: made.body["client_secret"]
                .as_str()
                .ok_or("a secret")?
                .to_owned(),
            id,
        })
    }

    /// The token route's answer to a sign-in with `id` and `secret` at `resource`.
    async fn sign_in(
        &self,
        (id, secret): (&str, &str),
        resource: &str,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let form = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "client_credentials")
            .append_pair("client_id", id)
            .append_pair("client_secret", secret)
            .append_pair("resource", resource)
            .finish();
        let request = Request::builder()
            .method("POST")
            .uri(TOKEN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form))?;
        let response = self.app.clone().oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, serde_json::from_slice(&bytes)?))
    }

    /// `credential` signs in to `ws`, and gets a token.
    async fn signed_in(&self, credential: &Credential, ws: Uuid) -> Result<Value, Box<dyn Error>> {
        let (status, body) = self
            .sign_in((&credential.id, &credential.secret), &resource(ws))
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }
}

fn claims(keys: &PlatformKeys, body: &Value) -> Result<McpClaims, Box<dyn Error>> {
    let token = body["access_token"].as_str().ok_or("a token")?;
    Ok(serde_json::from_value(
        keys.verify_at(token, SystemTime::now())?,
    )?)
}

#[tokio::test]
async fn a_credential_buys_a_short_token_of_the_agent_and_no_refresh_token() -> TestResult {
    let w = World::new().await?;
    let keys = w.load_signer()?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let credential = w.credential(&agent).await?;

    let body = w.signed_in(&credential, ws).await?;
    assert_eq!(body["token_type"], "Bearer");
    let left = body["expires_in"].as_u64().ok_or("a life")?;
    assert!((899..=900).contains(&left), "{left}");
    assert_eq!(
        body.get("refresh_token"),
        None,
        "the credential signs in again"
    );

    let claims = claims(&keys, &body)?;
    assert_eq!((claims.sub, claims.workspace_id), (agent.id, ws));
    assert_eq!(claims.client_id.to_string(), credential.id);
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 1, "a live row");

    let records = w.workspace_records(ws).await?;
    let issued: Vec<_> = records
        .iter()
        .filter(|(action, _)| action == "mcp_token.issue")
        .collect();
    assert_eq!(issued.len(), 1, "{records:?}");
    assert_eq!(
        issued[0].1,
        json!({"kind": "mcp", "grant_type": "client_credentials", "mcp_client": credential.id})
    );
    let used = "SELECT count(*) FROM agent_credentials \
                WHERE org_id = $1 AND agent_id = $2 AND last_used_at IS NOT NULL";
    assert_eq!(w.count(None, used, agent.id).await?, 1, "its use is noted");
    Ok(())
}

/// Every refusal of a credential reads the same, so none says which part was wrong.
#[tokio::test]
async fn a_credential_that_is_not_good_there_gets_no_token() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let (sales, ops) = (w.workspace("sales").await?, w.workspace("ops").await?);
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(sales, &agent).await?;
    let good = w.credential(&agent).await?;
    let pair = (good.id.as_str(), good.secret.as_str());
    let here = resource(sales);

    let answer = w.sign_in((pair.0, "kags_wrong"), &here).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "another secret");
    let answer = w.sign_in(pair, &resource(ops)).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "a workspace it is not in");
    let answer = w.sign_in(("nobody", pair.1), &here).await?;
    assert_eq!(answer.1["error"], "invalid_client", "no client id");
    let answer = w.sign_in(pair, "https://elsewhere.example.com/mcp").await?;
    assert_eq!(answer.1["error"], "invalid_target", "no address of ours");

    // Its other credential does not help it.
    let second = w.credential(&agent).await?;
    let answer = w.sign_in((pair.0, &second.secret), &here).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "the other credential's secret");

    w.exec(
        None,
        "UPDATE agent_credentials SET expires_at = now() - interval '1 second' \
         WHERE org_id = $1 AND agent_id = $2",
        &[w.org, agent.id],
    )
    .await?;
    let answer = w.sign_in(pair, &here).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "expired");
    assert_eq!(w.count(Some(sales), TOKENS, agent.id).await?, 0);
    assert_eq!(w.count(Some(ops), TOKENS, agent.id).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_token_ends_with_the_credential_that_bought_it() -> TestResult {
    let w = World::new().await?;
    let keys = w.load_signer()?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let (first, second) = (w.credential(&agent).await?, w.credential(&agent).await?);

    w.exec(
        None,
        "UPDATE agent_credentials SET expires_at = now() + interval '2 minutes' \
         WHERE org_id = $1 AND agent_id = $2",
        &[w.org, agent.id],
    )
    .await?;
    let body = w.signed_in(&first, ws).await?;
    let left = body["expires_in"].as_u64().ok_or("a life")?;
    assert!((1..=120).contains(&left), "{left}");
    let claims = claims(&keys, &body)?;
    assert!(claims.exp - claims.iat <= 120, "{claims:?}");

    // Deleting one credential ends its tokens, not the other's.
    w.signed_in(&second, ws).await?;
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 2);
    let admin = w.session(w.asha).await?;
    let gone = w.call(&admin, "DELETE", &first.uri, None, None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 1);
    let answer = w.sign_in((&first.id, &first.secret), &resource(ws)).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "deleted");
    w.signed_in(&second, ws).await?;
    Ok(())
}

#[tokio::test]
async fn a_suspended_or_deleted_agent_cannot_sign_in() -> TestResult {
    let w = World::new().await?;
    w.load_signer()?;
    let ws = w.workspace("sales").await?;
    let agent = w.agent("Support", person(w.asha)).await?;
    w.admit(ws, &agent).await?;
    let credential = w.credential(&agent).await?;
    let pair = (credential.id.as_str(), credential.secret.as_str());
    w.signed_in(&credential, ws).await?;

    let admin = w.session(w.asha).await?;
    let off = w.switch(&admin, &agent, "suspend", None).await?;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 0, "ended");
    let answer = w.sign_in(pair, &resource(ws)).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "suspended");

    let on = w.switch(&admin, &agent, "resume", None).await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    w.signed_in(&credential, ws).await?;

    let gone = w
        .call(&admin, "DELETE", &agent.uri, Some("*"), None)
        .await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    let answer = w.sign_in(pair, &resource(ws)).await?;
    assert_eq!(refused(&answer), NOT_GOOD, "deleted");
    assert_eq!(w.count(Some(ws), TOKENS, agent.id).await?, 0);
    Ok(())
}
