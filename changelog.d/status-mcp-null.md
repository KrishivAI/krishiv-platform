- Changed: `krishiv status --json` (and the last line of `install.sh`) answers `"mcp":null`: this release serves no
  MCP endpoint, because agents cannot sign in to it yet (there is no MCP token issuer, OAuth sign-in for agents,
  so the address `http://localhost:8470/w/default/mcp` is not served). Until then people use the console, and
  scripts use the HTTP API with a token.
