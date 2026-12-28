// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The platform MCP role (ARCH-CHANGE-1; layer 3, no store): MCP over streamable HTTP at `…/w/{workspace}/mcp`
//! with OAuth sign-in (the identity module verifies tokens of audience `krishiv:ws:<id>:mcp`), the tool
//! vocabulary 0.x, `server_status` (rule 5), and in phase 1 `run_query` through `platformd`'s internal
//! statement route (AO1-4). A tool argument that looks like a secret is refused before anything runs.

pub mod activity;
pub mod config;
pub mod errors;
pub mod internal;
mod mask;
pub mod proposals;
pub mod protocol;
mod rate;
mod redact;
/// The secret matcher, shared with the project deployments (which refuse a secret-looking parameter).
pub use krishiv_platform_types::secret_match as secret;
pub mod reads;
pub mod server;
pub mod setup;
pub mod spool;
pub mod statement;
pub mod status;
pub mod token;
pub mod vocabulary;

pub use activity::{ActivityRequest, ActivityWritten, McpActivity};
pub use config::{ConfigError, McpConfig};
pub use proposals::{McpProposals, ProposeRequest};
pub use reads::{McpReads, Read, ReadAnswer, ReadRequest};
pub use server::McpService;
pub use setup::{AgentClient, McpAddress, SetupError, SetupStep};
pub use statement::{StatementForm, StatementRequest, StatementRoute, StatementText};
pub use token::{DataTools, TokenRefused, TokenVerifier, VerifiedToken, mcp_audience};
pub use vocabulary::Vocabulary;
