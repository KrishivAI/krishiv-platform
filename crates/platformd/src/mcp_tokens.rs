// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`McpTokens`]: the verifier of MCP access tokens ([`TokenVerifier`]), asked at every request of an MCP address.
//!
//! A token is good when the `platform` key signed it and it is in its time ([`PlatformKeys::verify_at`]), and its live
//! row is there for the same organization, workspace, principal and client, its principal active and its workspace not
//! deleted. So the end of a sign-in, which deletes the rows, ends the token at once. Whether the principal may still
//! use the workspace is asked at each mint, at most fifteen minutes back, and again by what a tool call reads.
//!
//! A store that cannot answer is [`TokenRefused::Unavailable`], a `503`: a `401` would send every connected person to
//! the sign-in page for a short outage.

use std::sync::Arc;

use krishiv_platform_identity::signer::McpClaims;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_mcp::token::{TokenRefused, TokenVerifier, VerifiedToken};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::clock::Clock;
use krishiv_platform_types::{
    OrgId, PersonId, PlatformId as _, PrincipalKind, PrincipalRef, WorkspaceId,
};

use crate::serve::log;

/// The verifier over the install's published keys and `mcp_token_ids`.
#[derive(Debug, Clone)]
pub struct McpTokens {
    keys: PlatformKeys,
    store: Store,
    clock: Arc<dyn Clock>,
}

impl McpTokens {
    /// The verifier of tokens signed by one of `keys` and live in `store`, at `clock`'s time.
    #[must_use]
    pub const fn new(keys: PlatformKeys, store: Store, clock: Arc<dyn Clock>) -> Self {
        Self { keys, store, clock }
    }

    /// The workspace's name when the token is live.
    async fn live(&self, claims: &McpClaims) -> Result<Option<String>, StoreError> {
        let mut tx = self
            .store
            .workspace(claims.org_id, claims.workspace_id)
            .await?;
        // Only persons hold one so far; an agent's token is another kind of principal and comes with agents.
        let name = sqlx::query_scalar(
            "SELECT w.name FROM mcp_token_ids t \
             JOIN principals p ON p.org_id = t.org_id AND p.id = t.principal_id \
             JOIN workspaces w ON w.org_id = t.org_id AND w.id = t.workspace_id \
             WHERE t.org_id = $1 AND t.workspace_id = $2 AND t.jti = $3 AND t.principal_id = $4 \
               AND t.client_id = $5 AND t.expires_at > now() AND p.kind = 'person' \
               AND p.state = 'active' AND w.deleted_at IS NULL",
        )
        .bind(claims.org_id)
        .bind(claims.workspace_id)
        .bind(&claims.jti)
        .bind(claims.sub)
        .bind(claims.client_id.to_string())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(name)
    }
}

impl TokenVerifier for McpTokens {
    async fn verify(&self, bearer: &str) -> Result<VerifiedToken, TokenRefused> {
        let claims = self
            .keys
            .verify_at(bearer, self.clock.now().into())
            .map_err(|_| TokenRefused::Invalid)?;
        // Another token of the same key (a compute's member's) has other claims.
        let claims: McpClaims =
            serde_json::from_value(claims).map_err(|_| TokenRefused::Invalid)?;
        let workspace_name = self
            .live(&claims)
            .await
            .map_err(|e| {
                log("mcp_token", &format!("the live row could not be read: {e}"));
                TokenRefused::Unavailable
            })?
            .ok_or(TokenRefused::Invalid)?;
        Ok(VerifiedToken {
            org_id: OrgId::from_uuid(claims.org_id).to_string(),
            workspace_id: WorkspaceId::from_uuid(claims.workspace_id).to_string(),
            workspace_name,
            principal: PrincipalRef {
                kind: PrincipalKind::Person,
                id: PersonId::from_uuid(claims.sub).to_string(),
                name: None,
            },
            client_id: claims.client_id.to_string(),
            jti: claims.jti,
            audience: claims.aud,
        })
    }
}
