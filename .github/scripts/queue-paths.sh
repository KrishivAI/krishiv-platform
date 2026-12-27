#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# queue-paths.sh <base>: for the merge queue, prints `osv=` and `semgrep=`, each `true` when a file that check reads (what it
# scans, its settings, its scripts or ci.yml) differs between <base> and HEAD, else `false`: every pull request of the group ran
# both already. A failing git fails the script.
set -euo pipefail

base="${1:?usage: queue-paths.sh <base commit>}"
changed=$(git diff --no-renames --name-only "$base" HEAD)
own='^\.github/(workflows/ci\.yml|scripts/(queue-paths|ci-tool)\.sh|actions/setup/)'
touches() { if grep -qE "$own|$1" <<<"$changed"; then echo true; else echo false; fi; }
echo "osv=$(touches '(^|/)(Cargo\.lock|pnpm-lock\.yaml|uv\.lock|osv-scanner\.toml)$')"
echo "semgrep=$(touches '\.(rs|[cm]?[jt]sx?|svelte|html)$|(^|/)\.semgrepignore$|^\.github/(semgrep/|scripts/semgrep-rules\.sh)')"
