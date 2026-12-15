#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Scans the third-party images the release only references (deploy/images/third-party.toml: postgres, minio) and
# writes the findings that remain as a Markdown section for the release notes. Images we build (platformd, compute)
# are not scanned here: release.yml scans them strictly (any HIGH or CRITICAL with a fix fails).
# For each image, the release fails on:
#   - any CRITICAL finding, with or without a fix;
#   - any secret;
#   - a HIGH finding with a fix that the newer image of the tag the pin follows (`<name>_track` in third-party.toml)
#     no longer has: then the pin must move to that image first.
# What remains (HIGH with a fix that the tracked tag has too) goes to OUT_MD under "Known issues in third-party
# images", one row per finding with a link to the advisory. With nothing left, OUT_MD is empty.
# The scan uses the runner's platform (linux/amd64). Trivy settings (cache, auth) come from the environment.
# Usage: CRANE=<crane> TRIVY=<trivy> third-party-scan.sh OUT_MD
set -euo pipefail

out="${1:?usage: third-party-scan.sh OUT_MD}"
crane="${CRANE:?CRANE names the crane binary}"
trivy="${TRIVY:?TRIVY names the trivy binary}"
toml="$(dirname "$0")/../../deploy/images/third-party.toml"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/third-party-scan.XXXXXX")
trap 'rm -rf "$work"' EXIT

value() { sed -n "s/^$1 = \"\\(.*\\)\"\$/\\1/p" "$toml"; }
scan() { # image json: HIGH and CRITICAL vulnerabilities (fixed or not) and secrets, never a failing exit
  "$trivy" image -q --scanners vuln,secret --severity HIGH,CRITICAL --exit-code 0 --format json -o "$2" "$1"
}
# One line per finding: id, package, installed, fixed, severity (sorted, unique).
findings() {
  jq -r '[.Results[]? | .Vulnerabilities[]? | [.VulnerabilityID, .PkgName, .InstalledVersion,
    (.FixedVersion // ""), .Severity] | @tsv] | unique | .[]' "$1"
}

failed=0
: > "$work/known"
for name in postgres minio; do
  pin=$(value "$name")
  track=$(value "${name}_track")
  [[ "$pin" =~ @sha256:[0-9a-f]{64}$ ]] || { echo "::error::third-party.toml: $name is not pinned by digest"; exit 1; }
  [ -n "$track" ] || { echo "::error::third-party.toml: no ${name}_track (the tag the pin follows)"; exit 1; }
  scan "$pin" "$work/$name.json"
  findings "$work/$name.json" > "$work/$name.tsv"
  secrets=$(jq '[.Results[]? | .Secrets[]?] | length' "$work/$name.json")
  if [ "$secrets" != 0 ]; then
    echo "::error::$name: $secrets secret(s) in $pin"
    failed=1
  fi
  while IFS=$'\t' read -r id pkg _ _ sev; do
    if [ "$sev" = CRITICAL ]; then echo "::error::$name: CRITICAL $id in $pkg ($pin)"; failed=1; fi
  done < "$work/$name.tsv"

  # The newer image of the followed tag: a fixable HIGH it no longer has means the pin must move.
  pin_digest="${pin##*@}"
  track_digest=$("$crane" digest "$track")
  : > "$work/$name.track.tsv"
  if [ "$track_digest" != "$pin_digest" ]; then
    scan "${track%:*}@$track_digest" "$work/$name.track.json"
    findings "$work/$name.track.json" > "$work/$name.track.tsv"
  fi
  while IFS=$'\t' read -r id pkg installed fixed sev; do
    if [ "$sev" != HIGH ] || [ -z "$fixed" ]; then continue; fi
    if [ "$track_digest" != "$pin_digest" ] && ! cut -f1,2 "$work/$name.track.tsv" | grep -qxF "$id"$'\t'"$pkg"; then
      echo "::error::$name: $id in $pkg is fixed in $track ($track_digest): move the pin in deploy/images/third-party.toml"
      failed=1
      continue
    fi
    case "$id" in
      CVE-*) url="https://www.cve.org/CVERecord?id=$id" ;;
      GHSA-*) url="https://github.com/advisories/$id" ;;
      *) url=$(jq -r --arg id "$id" 'first(.Results[]?.Vulnerabilities[]? | select(.VulnerabilityID == $id) | .PrimaryURL) // ""' "$work/$name.json") ;;
    esac
    printf '| %s | %s | %s | %s | [%s](%s) |\n' "$name" "$pkg" "$installed" "$fixed" "$id" "$url" >> "$work/known"
  done < "$work/$name.tsv"
done

if [ -s "$work/known" ]; then
  {
    echo "## Known issues in third-party images"
    echo
    echo "The compose form references these images as their publishers ship them. At release time, the newest image"
    echo "of each followed tag still has the issues below; they are fixed in the named package versions, which the"
    echo "publishers have not shipped in an image yet. For production, use an external managed Postgres."
    echo
    echo "| Image | Package | Installed | Fixed in | Advisory |"
    echo "|---|---|---|---|---|"
    sort -u "$work/known"
  } > "$out"
else
  : > "$out"
fi
exit "$failed"
