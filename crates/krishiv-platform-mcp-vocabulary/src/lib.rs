// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv authors
//! The MCP tool vocabulary 0.x as data: `vocabulary.json` in rule 1's format. An Apache-2.0 island crate
//! (`licensing.toml`), so the engine's `krishiv-mcp-vocabulary` (MCP-E1) takes the file over at 1.0 without
//! relicensing. It holds data only; `krishiv-platform-mcp` parses, checks and serves it.

/// The vocabulary file, as committed.
pub const VOCABULARY_JSON: &str = include_str!("../vocabulary.json");
