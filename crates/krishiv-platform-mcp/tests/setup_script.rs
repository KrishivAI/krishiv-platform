// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `deploy/scripts/mcp-setup-check.sh` runs the page's own setup: every command and the Cursor block that
//! `setup_steps` generates appears in the script verbatim, with the address as `"$address"` (commands) or `%s`
//! (the block the script writes with `printf`). a script with its own copies could pass while the page writes
//! something else.

use std::error::Error;
use std::path::PathBuf;

use krishiv_platform_mcp::setup::setup_steps;
use krishiv_platform_mcp::{AgentClient, McpAddress, SetupStep};

#[test]
fn the_check_script_runs_the_generated_setup() -> Result<(), Box<dyn Error>> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/scripts/mcp-setup-check.sh");
    let script = std::fs::read_to_string(&path)?;
    let address = McpAddress::new("http://localhost:8470", "default", None)?;
    let url = address.as_str();
    for client in [
        AgentClient::ClaudeCode,
        AgentClient::Codex,
        AgentClient::Cursor,
    ] {
        for step in setup_steps(client, &address) {
            let expected = match step {
                SetupStep::Run(command) => command.replace(url, "\"$address\""),
                SetupStep::Json { block, .. } => block.to_string().replace(url, "%s"),
            };
            assert!(
                script.contains(&expected),
                "{}: the script does not run `{expected}` ({})",
                client.name(),
                path.display()
            );
        }
    }
    Ok(())
}
