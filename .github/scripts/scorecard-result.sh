#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The Scorecard result file of a release scan: refuses a missing or empty file, and one without checks. Prints the
# number of checks that have a result (the gate requires it). JSON (the command-line tool, release tags) holds
# `.checks[]` with a `.score`; SARIF (the action, default branch) holds `.runs[0].tool.driver.rules[]`.
set -euo pipefail
f="${1:?usage: scorecard-result.sh <file.json|file.sarif>}"
[ -s "$f" ] || { echo "::error::the Scorecard result $f is missing or empty" >&2; exit 1; }
case "$f" in
  *.json) n=$(jq -er '[.checks[]? | select(.score != null and .score >= 0)] | length' "$f") ;;
  *.sarif) n=$(jq -er '[.runs[0].tool.driver.rules[]?] | length' "$f") ;;
  *) echo "::error::$f is neither .json nor .sarif" >&2; exit 1 ;;
esac || { echo "::error::the Scorecard result $f is not valid" >&2; exit 1; }
[ "$n" -gt 0 ] || { echo "::error::the Scorecard result $f holds no check" >&2; exit 1; }
echo "$n"
