#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Trivy (misconfiguration) and kube-linter on Helm charts, for security-scans.yml. A chart that needs values does not
# render without them, and Trivy then logs an error, scans nothing and exits 0: so each chart gets the values an install
# must set, and a chart of which Trivy checked nothing fails. A new chart with values of its own adds them here.
# Trivy's severity and exit code come from the caller's TRIVY_* variables.
# Usage: TRIVY=<trivy> KUBE_LINTER=<kube-linter> chart-scan.sh CHART_DIR...
set -euo pipefail

trivy="${TRIVY:?TRIVY names the trivy binary}"
kube_linter="${KUBE_LINTER:?KUBE_LINTER names the kube-linter binary}"
[ $# -gt 0 ] || { echo "usage: chart-scan.sh CHART_DIR..." >&2; exit 64; }
report=$(mktemp)
trap 'rm -f "$report"' EXIT
for chart in "$@"; do
  values=()
  case "$(basename "$chart")" in
    krishiv) values=(--helm-set "installId=scan,platformd.consoleUrl=https://console.example,platformd.allowPlainHttpInCluster=true") ;;
  esac
  # Every severity and no exit code: this run only counts what was checked.
  "$trivy" config "${values[@]}" --severity UNKNOWN,LOW,MEDIUM,HIGH,CRITICAL --exit-code 0 --format json --output "$report" "$chart"
  checked=$(jq '[.Results[]? | .MisconfSummary // {} | (.Successes // 0) + (.Failures // 0)] | add // 0' "$report")
  [ "$checked" -gt 0 ] || { echo "::error::Trivy checked nothing in $chart: it did not render (chart-scan.sh sets its values)"; exit 1; }
  echo "$chart: Trivy made $checked checks"
  "$trivy" config "${values[@]}" "$chart"
  "$kube_linter" lint --fail-if-no-objects-found "$chart"
done
