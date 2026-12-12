#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Which targets the security scans have in this tree (security-scans.yml, the 0.1 security CI row). Prints
# `name=true|false` lines for $GITHUB_OUTPUT and a summary line per target. REQUIRE=true (a release) fails when any
# target is missing, so a release is never signed off by a scan that had nothing to scan. Targets: the compose
# form's template (deploy/compose/compose.yml, OD1 form 1), the committed openapi.json, the Dockerfiles (git
# ls-files), all required; the Helm charts (charts/*/Chart.yaml, OD4) are scanned when present and not required (0.1
# ships no chart). The images the compose form runs are scanned by digest in release.yml's `images` job, where they
# are built and resolved (the template names no image, only placeholders).
set -euo pipefail

require="${REQUIRE:-false}"
missing=()

say() { # name present description
  echo "$1=$2"
  if [ "$2" = true ]; then
    echo "scan target $1: present ($3)" >&2
  else
    echo "scan target $1: missing ($3)" >&2
    missing+=("$1")
  fi
}

[ -f deploy/compose/compose.yml ] && compose=true || compose=false
say compose "$compose" "deploy/compose/compose.yml"
[ -f openapi.json ] && openapi=true || openapi=false
say openapi "$openapi" "openapi.json"
charts=""
[ -d charts ] && charts=$(find charts -mindepth 2 -maxdepth 2 -name Chart.yaml | sort | xargs -r -n1 dirname | tr '\n' ' ')
if [ -n "$charts" ]; then
  say charts true "$charts"
else
  echo "charts=false"
  echo "scan target charts: none (charts/*/Chart.yaml; not required)" >&2
fi
dockerfiles=$(git ls-files '*Dockerfile*' | tr '\n' ' ')
if [ -n "$dockerfiles" ]; then
  say dockerfiles true "$dockerfiles"
else
  say dockerfiles false "no Dockerfile in the tree"
fi
echo "chart_dirs=${charts% }"
echo "dockerfile_list=${dockerfiles% }"

if [ "${#missing[@]}" -gt 0 ]; then
  if [ "$require" = true ]; then
    echo "::error::release scans need every target; missing: ${missing[*]}" >&2
    exit 1
  fi
  echo "::notice::scans skipped for missing targets: ${missing[*]} (a release refuses this)" >&2
fi
