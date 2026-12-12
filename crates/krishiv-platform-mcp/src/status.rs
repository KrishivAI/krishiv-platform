// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `server_status`: the server's name, release, MCP protocol versions and the vocabulary versions it
//! serves, as structured content from 0.1, with a one-line text summary outside the contract.

use serde_json::Value;

use crate::protocol::{LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::vocabulary::Vocabulary;

/// The server's name in `serverInfo` and `server_status`.
pub const SERVER_NAME: &str = "krishiv-platform-mcp";
/// The server's release.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The structured `server_status` answer at an address whose base (no major, no compute) is `address`, for a
/// caller who is listed `tools`.
#[must_use]
pub fn status_payload(vocabulary: &Vocabulary, address: &str, tools: &[&str]) -> Value {
    let major = vocabulary
        .vocabulary_version
        .split('.')
        .next()
        .and_then(|m| m.parse::<u64>().ok())
        .unwrap_or(0);
    let preview: Vec<Value> = vocabulary
        .preview_tools(tools)
        .into_iter()
        .map(|name| serde_json::json!({ "name": name }))
        .collect();
    serde_json::json!({
        "name": SERVER_NAME,
        "version": SERVER_VERSION,
        "protocolVersion": LATEST_PROTOCOL_VERSION,
        "supportedVersions": SUPPORTED_PROTOCOL_VERSIONS,
        "readOnly": vocabulary.read_only(tools),
        "vocabularyVersion": vocabulary.vocabulary_version,
        // Phase 1 serves the data tools from this file; per compute from MCP-E1 (rule 5).
        "dataToolsVersion": vocabulary.vocabulary_version,
        // Major 0 has no selector address of its own (rule 2): the address without a major serves it.
        "majors": [{ "major": major, "address": address }],
        "previewTools": preview,
        "deprecatedTools": [],
    })
}

/// The `tools/call` result of `server_status`.
#[must_use]
pub fn status_result(vocabulary: &Vocabulary, address: &str, tools: &[&str]) -> Value {
    let payload = status_payload(vocabulary, address, tools);
    let text = format!(
        "{SERVER_NAME} {SERVER_VERSION}, MCP {LATEST_PROTOCOL_VERSION}, tool vocabulary {}",
        vocabulary.vocabulary_version
    );
    serde_json::json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": payload,
        "isError": false,
    })
}
