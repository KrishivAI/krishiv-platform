#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
#
# AO1-3's check: run each agent's MCP setup command exactly as the page writes it, in a throwaway HOME and
# project folder, and check the agent then lists the server. With --signed-in the server must also be
# connected, which needs the person's browser sign-in first (the RC run, Thu 12-03), so the CI form leaves it
# off.
#
#   deploy/scripts/mcp-setup-check.sh [--signed-in] [--allow-missing] [ADDRESS]
#
# ADDRESS defaults to http://localhost:8470/w/default/mcp. A client that is not installed fails the run unless
# --allow-missing. Cursor has no command: its JSON block is written to .cursor/mcp.json and parsed back.
#
# Each agent runs with HOME, XDG_CONFIG_HOME, CLAUDE_CONFIG_DIR and CODEX_HOME all inside a throwaway folder, so
# a person's own agent configuration is never written even when they set CLAUDE_CONFIG_DIR or CODEX_HOME (Claude
# Code and Codex write there, not under HOME). Claude Code's own "File modified" line is checked to name a file
# inside that folder. Fable review of 880b66f, finding 4. That check reads Claude Code's own wording ("File
# modified: <path>"); if a release rewords it, the run fails (the safe side): update the pattern.
#
# The commands and the Cursor block below are the page's own: crates/krishiv-platform-mcp/tests/setup_script.rs
# checks each line `setup_steps` generates appears here verbatim, with the address as "$address" (or %s), so the
# script cannot pass while the page writes something else. Every list command must exit 0 before its output is
# read. With --signed-in, Claude Code opens in the sandbox first so the operator can sign in and authorize the
# server there (run /mcp, choose krishiv, then /exit); Cursor's CLI shows no connection state, so Cursor is
# reported as "check", never as a pass, in that mode.
set -u

signed_in=0
allow_missing=0
address=
usage() { echo "usage: $0 [--signed-in] [--allow-missing] [ADDRESS]" >&2; exit 64; }
for arg in "$@"; do
  case $arg in
    --signed-in) signed_in=1 ;;
    --allow-missing) allow_missing=1 ;;
    -*) usage ;;
    '') usage ;;
    *) [ -z "$address" ] || usage; address=$arg ;;
  esac
done
[ -n "$address" ] || address=http://localhost:8470/w/default/mcp
# The characters McpAddress::new allows (setup.rs `safe`); no `[` `]`, a glob in zsh.
case $address in
  *[!A-Za-z0-9._~:/%-]*) echo "refused: the address has a character the page never writes" >&2; exit 64 ;;
esac

work=$(mktemp -d) || exit 1
trap 'rm -rf "$work"' EXIT
failed=0
pass() { echo "ok   $1"; }
check() { echo "check $1"; }
fail() { echo "FAIL $1"; failed=1; }
missing() {
  if [ "$allow_missing" = 1 ]; then echo "skip $1: not installed"; else fail "$1: not installed"; fi
}

# Each agent runs with its home, config folders and working folder inside $work (see the header).
in_sandbox() {
  (cd "$work/project" && HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config" \
    CLAUDE_CONFIG_DIR="$work/home/.claude" CODEX_HOME="$work/home/.codex" "$@")
}
mkdir -p "$work/home/.claude" "$work/home/.codex" "$work/project"

# Claude Code
if command -v claude >/dev/null 2>&1; then
  if added=$(in_sandbox claude mcp add --transport http krishiv "$address" 2>&1); then
    case $added in
      *"File modified: $work/"*) ;;
      *) fail "claude-code: did not name a file inside the sandbox: $added" ;;
    esac
    if [ "$signed_in" = 1 ]; then
      echo "Claude Code opens in the sandbox: sign in, run /mcp, choose krishiv and authorize it, then /exit." >&2
      in_sandbox claude </dev/tty >/dev/tty 2>&1 || fail "claude-code: the sign-in session failed"
    fi
    if list=$(in_sandbox claude mcp list 2>&1); then
      case $list in
        *"krishiv: $address"*)
          if [ "$signed_in" = 1 ]; then
            case $list in *"krishiv: $address (HTTP) - ✓ Connected"*) pass claude-code ;; *) fail "claude-code: listed, not connected" ;; esac
          else pass claude-code; fi ;;
        *) fail "claude-code: not listed" ;;
      esac
    else fail "claude-code: mcp list failed: $list"; fi
  else fail "claude-code: mcp add failed"; fi
else missing claude-code; fi

# Codex: add, then the OAuth login (a browser sign-in, so only with --signed-in)
if command -v codex >/dev/null 2>&1; then
  if in_sandbox codex mcp add krishiv --url "$address" >/dev/null 2>&1; then
    if list=$(in_sandbox codex mcp list 2>&1); then
      case $list in
        *krishiv*"$address"*)
          if [ "$signed_in" = 1 ]; then
            if in_sandbox codex mcp login krishiv; then pass codex; else fail "codex: login failed"; fi
          else pass codex; fi ;;
        *) fail "codex: not listed" ;;
      esac
    else fail "codex: mcp list failed: $list"; fi
  else fail "codex: mcp add failed"; fi
else missing codex; fi

# Cursor: the JSON block, checked as JSON
mkdir -p "$work/project/.cursor"
printf '{"mcpServers":{"krishiv":{"url":"%s"}}}\n' "$address" >"$work/project/.cursor/mcp.json"
if command -v python3 >/dev/null 2>&1; then
  if python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["mcpServers"]["krishiv"]=={"url":sys.argv[2]}' \
    "$work/project/.cursor/mcp.json" "$address" 2>/dev/null; then
    pass cursor-json
  else fail "cursor-json: does not parse back"; fi
elif [ "$allow_missing" = 1 ]; then echo "skip cursor-json: no python3"
else fail "cursor-json: no python3 to parse it back"; fi
if command -v cursor-agent >/dev/null 2>&1; then
  if list=$(in_sandbox cursor-agent mcp list 2>&1); then
    case $list in
      *krishiv*)
        if [ "$signed_in" = 1 ]; then
          check "cursor: listed by name only; cursor-agent shows no connection state, so confirm krishiv is connected in Cursor's MCP settings"
        else pass cursor; fi ;;
      *) fail "cursor: not listed" ;;
    esac
  else fail "cursor: mcp list failed: $list"; fi
else missing cursor; fi

exit "$failed"
