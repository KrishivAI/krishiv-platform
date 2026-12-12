// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The MCP setup for each agent (AO1-3): the exact command for Claude Code, Codex and Cursor, and a generic JSON
//! block. Each names the install's MCP address and nothing else: sign-in is the role's OAuth in the browser, so
//! no command carries a password, a header or a pasted token. The text is built only from an address that passed
//! [`McpAddress::new`], whose characters are all safe unquoted in a POSIX shell and inside a JSON string.

use serde_json::{Value, json};

use crate::config::{ConfigError, check_address};
use crate::server::address_path;

/// The name each agent lists the server under.
pub const SERVER_NAME: &str = "krishiv";

/// An agent the setup has a form for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentClient {
    /// Claude Code (`claude mcp add`).
    ClaudeCode,
    /// Codex (`codex mcp add`, then `codex mcp login` for the OAuth sign-in).
    Codex,
    /// Cursor (`.cursor/mcp.json`).
    Cursor,
    /// Any other agent that speaks MCP over streamable HTTP with OAuth.
    Generic,
}

impl AgentClient {
    /// Every client, in the page's order.
    pub const ALL: [Self; 4] = [Self::ClaudeCode, Self::Codex, Self::Cursor, Self::Generic];

    /// The client's name on the command line and in JSON.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Generic => "generic",
        }
    }

    /// The client named `name` (as [`AgentClient::name`] gives it).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// Why no setup is given for an address.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetupError {
    /// Not HTTPS, and not plain HTTP on loopback.
    #[error(transparent)]
    Address(#[from] ConfigError),
    /// A character that would need quoting in a shell (zsh included: `[` `]` of an IPv6 host are a glob) or a
    /// JSON string, or that carries user info, a query or a fragment (`@`, `?`, `#`): the address the setup
    /// names is the bare MCP address.
    #[error("the MCP address has the character {0:?}, which the setup does not write")]
    Character(char),
}

/// The MCP address of one workspace (and optionally one compute), checked for the setup text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAddress(String);

impl McpAddress {
    /// `public_base` + `/w/{workspace}/mcp[/c/{compute}]`, segments percent-encoded.
    ///
    /// # Errors
    /// [`SetupError::Address`] when `public_base` is plain HTTP off loopback, not HTTP at all, or has no host
    /// or an invalid port;
    /// [`SetupError::Character`] when the address (base or a name) holds a character outside
    /// `A-Z a-z 0-9 - . _ ~ : / %`.
    pub fn new(
        public_base: &str,
        workspace: &str,
        compute: Option<&str>,
    ) -> Result<Self, SetupError> {
        let base = public_base.trim_end_matches('/');
        if let Some(bad) = base.chars().find(|c| !safe(*c)) {
            return Err(SetupError::Character(bad));
        }
        check_address(base)?;
        // The path is checked too: `address_path` keeps a segment's sub-delimiters raw (so the address stays
        // string-equal to the role's `resource`), and `$`, `;`, `&`, `'`, `(`, `!`, `*` mean something to a
        // shell. Fable review of 880b66f, finding 2.
        let address = format!("{base}{}", address_path(workspace, compute));
        if let Some(bad) = address.chars().find(|c| !safe(*c)) {
            return Err(SetupError::Character(bad));
        }
        Ok(Self(address))
    }

    /// The address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Characters the setup writes unquoted: the unreserved set, `%` of an encoded byte, and the delimiters of
/// scheme, port and path. Not `[` `]`: an unquoted word with them is a glob, and zsh (macOS's default shell)
/// stops with "no matches found", so an IPv6 literal host is refused (the install's address is `localhost`).
/// Fable review of 880b66f, finding 3.
fn safe(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | ':' | '/' | '%')
}

/// One step of an agent's setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStep {
    /// A command the agent runs in a shell.
    Run(String),
    /// A JSON block merged into the agent's MCP configuration file (`file` when the agent has a fixed one).
    Json {
        /// The file, relative to the project folder.
        file: Option<&'static str>,
        /// The block.
        block: Value,
    },
}

/// The setup of `client` for `address`: the steps, in order.
#[must_use]
pub fn setup_steps(client: AgentClient, address: &McpAddress) -> Vec<SetupStep> {
    let url = address.as_str();
    match client {
        AgentClient::ClaudeCode => vec![SetupStep::Run(format!(
            "claude mcp add --transport http {SERVER_NAME} {url}"
        ))],
        AgentClient::Codex => vec![
            SetupStep::Run(format!("codex mcp add {SERVER_NAME} --url {url}")),
            SetupStep::Run(format!("codex mcp login {SERVER_NAME}")),
        ],
        AgentClient::Cursor => vec![SetupStep::Json {
            file: Some(".cursor/mcp.json"),
            block: json!({ "mcpServers": { SERVER_NAME: { "url": url } } }),
        }],
        AgentClient::Generic => vec![SetupStep::Json {
            file: None,
            block: json!({ "mcpServers": { SERVER_NAME: { "type": "http", "url": url } } }),
        }],
    }
}

/// Every client's setup as JSON (`krishiv mcp config --json`, the onboarding page's step 5):
/// `{"address", "server_name", "clients": [{"client", "steps": [{"run"} | {"file", "json"}]}]}`.
#[must_use]
pub fn setup_json(address: &McpAddress) -> Value {
    let clients: Vec<Value> = AgentClient::ALL
        .into_iter()
        .map(|client| {
            let steps: Vec<Value> = setup_steps(client, address)
                .into_iter()
                .map(|step| match step {
                    SetupStep::Run(command) => json!({ "run": command }),
                    SetupStep::Json { file, block } => json!({ "file": file, "json": block }),
                })
                .collect();
            json!({ "client": client.name(), "steps": steps })
        })
        .collect();
    json!({ "address": address.as_str(), "server_name": SERVER_NAME, "clients": clients })
}

/// The steps as text for a terminal: commands one per line, a JSON block on one line after the file it goes
/// in.
#[must_use]
pub fn setup_text(client: AgentClient, address: &McpAddress) -> String {
    let mut out = String::new();
    for step in setup_steps(client, address) {
        match step {
            SetupStep::Run(command) => out.push_str(&command),
            SetupStep::Json {
                file: Some(file),
                block,
            } => {
                out.push_str(&format!("add to {file}: {block}"));
            }
            SetupStep::Json { file: None, block } => out.push_str(&block.to_string()),
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Result<McpAddress, SetupError> {
        McpAddress::new("http://localhost:8470", "default", None)
    }

    #[test]
    fn the_page_commands_for_the_local_install() -> Result<(), SetupError> {
        let a = local()?;
        assert_eq!(a.as_str(), "http://localhost:8470/w/default/mcp");
        assert_eq!(
            setup_text(AgentClient::ClaudeCode, &a),
            "claude mcp add --transport http krishiv http://localhost:8470/w/default/mcp\n"
        );
        assert_eq!(
            setup_text(AgentClient::Codex, &a),
            "codex mcp add krishiv --url http://localhost:8470/w/default/mcp\ncodex mcp login krishiv\n"
        );
        assert_eq!(
            setup_text(AgentClient::Cursor, &a),
            "add to .cursor/mcp.json: {\"mcpServers\":{\"krishiv\":{\"url\":\"http://localhost:8470/w/default/mcp\"}}}\n"
        );
        assert_eq!(
            setup_text(AgentClient::Generic, &a),
            "{\"mcpServers\":{\"krishiv\":{\"type\":\"http\",\"url\":\"http://localhost:8470/w/default/mcp\"}}}\n"
        );
        Ok(())
    }

    #[test]
    fn segments_are_encoded_and_a_compute_is_named() -> Result<(), SetupError> {
        let a = McpAddress::new("https://krishiv.example.com/", "sales team", Some("étl"))?;
        assert_eq!(
            a.as_str(),
            "https://krishiv.example.com/w/sales%20team/mcp/c/%C3%A9tl"
        );
        Ok(())
    }

    /// Fable review of 880b66f, finding 3: `[` `]` are a glob in zsh, so an IPv6 literal host is refused.
    #[test]
    fn an_ipv6_literal_host_is_refused() {
        assert_eq!(
            McpAddress::new("http://[::1]:8470", "default", None),
            Err(SetupError::Character('['))
        );
    }

    /// Fable review of 880b66f, finding 2: a name's raw sub-delimiters never reach the setup text.
    #[test]
    fn a_name_with_a_shell_character_is_refused() {
        for bad in ['$', '&', '\'', '(', ')', '*', ';', '!', '@', '+'] {
            let name = format!("a{bad}b");
            assert_eq!(
                McpAddress::new("http://localhost:8470", &name, None),
                Err(SetupError::Character(bad)),
                "workspace {name}"
            );
            assert_eq!(
                McpAddress::new("http://localhost:8470", "default", Some(&name)),
                Err(SetupError::Character(bad)),
                "compute {name}"
            );
        }
        assert_eq!(
            McpAddress::new("http://localhost:8470", "$(id)", None),
            Err(SetupError::Character('$'))
        );
    }

    #[test]
    fn unsafe_or_remote_plain_addresses_are_refused() {
        for (base, bad) in [
            ("https://x.example.com/$(id)", '$'),
            ("https://x.example.com;rm", ';'),
            ("https://x.example.com/a b", ' '),
            ("https://user:pw@x.example.com", '@'),
            ("https://x.example.com/?token=1", '?'),
            ("https://x.example.com/#f", '#'),
            ("https://x.example.com/\"", '"'),
            ("https://x.example.com/'", '\''),
        ] {
            assert_eq!(
                McpAddress::new(base, "default", None),
                Err(SetupError::Character(bad)),
                "{base}"
            );
        }
        assert!(matches!(
            McpAddress::new("http://10.0.0.5:8470", "default", None),
            Err(SetupError::Address(ConfigError::PlainHttp(_)))
        ));
        assert!(matches!(
            McpAddress::new("ftp://localhost", "default", None),
            Err(SetupError::Address(ConfigError::NotHttp(_)))
        ));
        for base in [
            "https://example.test:abc",
            "https://:443",
            "https://example.test:99999",
        ] {
            assert!(
                matches!(
                    McpAddress::new(base, "default", None),
                    Err(SetupError::Address(ConfigError::Authority(_)))
                ),
                "{base}"
            );
        }
    }

    #[test]
    fn json_lists_every_client_and_names_only_the_address() -> Result<(), SetupError> {
        let a = local()?;
        let v = setup_json(&a);
        assert_eq!(v["address"], a.as_str());
        assert_eq!(v["server_name"], SERVER_NAME);
        let names: Vec<&str> = v["clients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["client"].as_str())
            .collect();
        assert_eq!(names, ["claude-code", "codex", "cursor", "generic"]);
        assert_eq!(
            v["clients"][1]["steps"][1]["run"],
            "codex mcp login krishiv"
        );
        assert_eq!(v["clients"][2]["steps"][0]["file"], ".cursor/mcp.json");
        assert!(v["clients"][3]["steps"][0]["file"].is_null());
        // No step carries a header, a token or a secret-looking argument.
        let text = v.to_string();
        for word in ["header", "Bearer", "token", "--client-secret", "-H "] {
            assert!(!text.contains(word), "{word}");
        }
        assert!(crate::secret::find_secret(&text).is_none());
        Ok(())
    }

    #[test]
    fn client_names_round_trip() {
        for c in AgentClient::ALL {
            assert_eq!(AgentClient::from_name(c.name()), Some(c));
        }
        assert_eq!(AgentClient::from_name("claude"), None);
    }
}
