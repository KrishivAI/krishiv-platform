// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The MCP revisions this server negotiates over `initialize`, and the JSON-RPC shapes it answers with.
//! The stateless revision `2026-07-28` (no `initialize`; the engine advertises it) is not served yet: the
//! session binding.3 needs the handshake.

use serde_json::Value;

/// The newest revision this server speaks.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Every revision it negotiates, oldest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-11-25"];

/// JSON-RPC: the request is not a valid request object (or is a batch).
pub const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC: unknown method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: bad params, an unknown tool.
pub const INVALID_PARAMS: i64 = -32602;
/// JSON-RPC: the body is not JSON.
pub const PARSE_ERROR: i64 = -32700;

/// The revision to answer an `initialize` asking for `requested`: the same when supported, else the newest.
#[must_use]
pub fn negotiate(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|v| **v == r))
        .copied()
        .unwrap_or(LATEST_PROTOCOL_VERSION)
}

/// A JSON-RPC success.
#[must_use]
pub fn ok(id: &Value, result: Value) -> Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// A JSON-RPC error.
#[must_use]
pub fn error(id: &Value, code: i64, message: &str) -> Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_echoes_a_supported_revision_else_the_newest() {
        assert_eq!(negotiate(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate(Some("2024-11-05")), LATEST_PROTOCOL_VERSION);
        assert_eq!(negotiate(None), LATEST_PROTOCOL_VERSION);
    }
}
