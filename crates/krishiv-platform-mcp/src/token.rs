// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who calls: the verified platform token (TM10). The identity module verifies the signature, expiry and
//! revocation behind [`TokenVerifier`]; this crate checks the audience, whole, and that the token's workspace
//! is the address's. The token itself never leaves the role: platform calls name the principal, the OAuth
//! client and the token's `jti` instead.

use std::future::Future;

use krishiv_platform_types::PrincipalRef;

use crate::vocabulary::ToolDef;

/// The audience an MCP token must carry for workspace `workspace_id`: `krishiv:ws:<id>:mcp` (TM10).
#[must_use]
pub fn mcp_audience(workspace_id: &str) -> String {
    format!("krishiv:ws:{workspace_id}:mcp")
}

/// Whether `audience` is the MCP audience of `workspace_id`. Compared whole, never by prefix:
/// `krishiv:ws:<id>` and `krishiv:ws:<id>:mcp:x` are refused.
#[must_use]
pub fn is_mcp_audience(audience: &str, workspace_id: &str) -> bool {
    audience == mcp_audience(workspace_id)
}

/// What a workspace's `mcp_data_tools` setting leaves its MCP callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataTools {
    /// Every tool.
    On,
    /// No tool that returns data.
    MetadataOnly,
    /// No data tool.
    Off,
}

impl DataTools {
    /// The stored setting. A value this release does not know allows the least.
    #[must_use]
    pub fn from_setting(value: &str) -> Self {
        match value {
            "on" => Self::On,
            "metadata_only" => Self::MetadataOnly,
            _ => Self::Off,
        }
    }

    /// The setting's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::MetadataOnly => "metadata_only",
            Self::Off => "off",
        }
    }

    /// Whether `tool` is served under this setting. `off` is never wider than `metadata_only`.
    #[must_use]
    pub fn allows(self, tool: &ToolDef) -> bool {
        match self {
            Self::On => true,
            // `sample_rows` returns data only through that argument, which is refused here.
            Self::MetadataOnly => tool.returns_data != "yes",
            Self::Off => tool.returns_data == "no" && tool.group != "data",
        }
    }
}

/// A token the identity module verified (signature, expiry, revocation of its `jti`).
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedToken {
    /// The organization.
    pub org_id: String,
    /// The workspace's id.
    pub workspace_id: String,
    /// The workspace's name (an address may name the workspace by id or name, `api.md` root 1).
    pub workspace_name: String,
    /// Who the token is for: a person or an agent ((b)).
    pub principal: PrincipalRef,
    /// The OAuth client the token was issued to.
    pub client_id: String,
    /// The token's id.
    pub jti: String,
    /// The token's `aud`, as issued.
    pub audience: String,
    /// The workspace's `mcp_data_tools`, read with the token.
    pub data_tools: DataTools,
    /// The tool calls a minute the principal may make in this workspace, on each replica.
    pub calls_per_minute: u64,
}

impl std::fmt::Debug for VerifiedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedToken")
            .field("org_id", &self.org_id)
            .field("workspace_id", &self.workspace_id)
            .field("principal", &self.principal)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// Why a bearer token is refused. The answer is the same `401` for each (no oracle), and the reason is for metrics,
/// with two exceptions, since a client takes a `401` as "sign in again": [`Unavailable`](Self::Unavailable) is a
/// `503` and [`Off`](Self::Off) a `404`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenRefused {
    /// No `Authorization: Bearer` header.
    #[error("no bearer token")]
    Missing,
    /// Bad signature, expired, revoked, unknown or malformed.
    #[error("the token is not valid")]
    Invalid,
    /// Valid, but its audience is not this workspace's MCP audience.
    #[error("the token is for another audience")]
    Audience,
    /// Valid, but for another workspace than the address names.
    #[error("the token is for another workspace")]
    Workspace,
    /// Good, but its workspace has MCP switched off: signing in again would not help.
    #[error("the workspace has MCP switched off")]
    Off,
    /// Nobody could tell whether it is good: the store did not answer. The client may try the same token again.
    #[error("the token could not be checked")]
    Unavailable,
}

/// The identity module's verifier of platform tokens.
pub trait TokenVerifier: Send + Sync + 'static {
    /// Verifies `bearer` (the text after `Bearer `): signature, expiry, the live `jti`.
    fn verify(
        &self,
        bearer: &str,
    ) -> impl Future<Output = Result<VerifiedToken, TokenRefused>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audiences_are_compared_whole() {
        assert!(is_mcp_audience("krishiv:ws:ws_1:mcp", "ws_1"));
        for wrong in [
            "krishiv:ws:ws_1",
            "krishiv:ws:ws_1:mcp:x",
            "krishiv:ws:ws_10:mcp",
            "krishiv:ws:ws_1:MCP",
            " krishiv:ws:ws_1:mcp",
        ] {
            assert!(!is_mcp_audience(wrong, "ws_1"), "{wrong}");
        }
    }

    #[test]
    fn a_setting_that_is_not_known_serves_no_data_tool() {
        for (stored, read) in [
            ("on", DataTools::On),
            ("metadata_only", DataTools::MetadataOnly),
            ("off", DataTools::Off),
            ("", DataTools::Off),
            ("ON", DataTools::Off),
        ] {
            assert_eq!(DataTools::from_setting(stored), read, "{stored:?}");
        }
    }
}
