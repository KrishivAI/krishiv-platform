// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The MCP tool vocabulary 0.x as data: `vocabulary.json` in rule 1's format. An Apache-2.0 island crate
//! (`licensing.toml`), so the engine's `krishiv-mcp-vocabulary` (MCP-E1) takes the file over at 1.0 without
//! relicensing. It holds data only; `krishiv-platform-mcp` parses, checks and serves it.

/// The vocabulary file, as committed.
pub const VOCABULARY_JSON: &str = include_str!("../vocabulary.json");

/// Tools agreed on and not served: each moves to [`VOCABULARY_JSON`] with the code that serves it. `query_history`,
/// `get_query_profile` and `sql_reference` are not here: their schemas are the engine's.
pub const VOCABULARY_DRAFT_JSON: &str = include_str!("../vocabulary.draft.json");
