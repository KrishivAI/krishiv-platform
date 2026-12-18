#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Scans the third-party images the release only references (every `<name> = ` line of
# deploy/images/third-party.toml), for linux/amd64 and linux/arm64, and writes the findings that remain as a Markdown section for the release notes.
# Images we build (platformd, compute, postgres) are not scanned here: release.yml scans them strictly (any HIGH or CRITICAL
# with a fix fails, no exception list).
# For each image and architecture, the release fails on:
#   - a HIGH or CRITICAL finding that the newer image of the tag the pin follows (`<name>_track`) no longer has: the
#     pin must move to that image first;
#   - any secret, except the one file `<name>_packaged_key` names: a private key the publisher's packages generate
#     while the image is built (so the same in every copy of the image, and not used by the compose form).
# What remains (HIGH and CRITICAL, with a fix in a package version or none yet, that the newest image of the tag has
# too) goes to OUT_MD under "Known issues in third-party images", one row per finding with a link to the advisory.
# With nothing left, OUT_MD is empty.
# Trivy settings (cache, auth) come from the environment; THIRD_PARTY_TOML overrides the list (for the test).
# Usage: CRANE=<crane> TRIVY=<trivy> third-party-scan.sh OUT_MD
set -euo pipefail

out="${1:?usage: third-party-scan.sh OUT_MD}"
crane="${CRANE:?CRANE names the crane binary}"
trivy="${TRIVY:?TRIVY names the trivy binary}"
toml="${THIRD_PARTY_TOML:-$(dirname "$0")/../../deploy/images/third-party.toml}"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/third-party-scan.XXXXXX")
trap 'rm -rf "$work"' EXIT

value() { sed -n "s/^$1 = \"\\(.*\\)\"\$/\\1/p" "$toml"; }
# The repository of a reference, with Docker Hub's implied prefixes made explicit: `postgres:16` and
# `docker.io/library/postgres@sha256:...` both give docker.io/library/postgres.
repo() {
  local r="${1%@*}"
  case "${r##*/}" in *:*) r="${r%:*}" ;; esac
  case "$r" in
    */*) case "${r%%/*}" in *.*|*:*|localhost) ;; *) r="docker.io/$r" ;; esac ;;
    *) r="docker.io/$r" ;;
  esac
  case "$r" in docker.io/*/*) ;; docker.io/*) r="docker.io/library/${r#docker.io/}" ;; esac
  printf '%s\n' "$r"
}
scan() { # image arch json: HIGH and CRITICAL vulnerabilities (fixed or not) and secrets, never a failing exit
  "$trivy" image -q --platform "linux/$2" --scanners vuln,secret --severity HIGH,CRITICAL --exit-code 0 \
    --format json -o "$3" "$1"
}
# One line per finding: id, package, installed, fixed (`-` for none: `read` with a tab IFS merges empty fields),
# severity (sorted, unique).
findings() {
  jq -r '[.Results[]? | .Vulnerabilities[]? | [.VulnerabilityID, .PkgName, .InstalledVersion,
    (if (.FixedVersion // "") == "" then "-" else .FixedVersion end), .Severity] | @tsv] | unique | .[]' "$1"
}

failed=0
: > "$work/known"
# An image's line is its name alone; `<name>_track` and `<name>_packaged_key` say more about it.
mapfile -t names < <(sed -n 's/^\([a-z0-9-]*\) = .*/\1/p' "$toml")
[ "${#names[@]}" -gt 0 ] || { echo "::error::$toml names no image"; exit 1; }
for name in "${names[@]}"; do
  pin=$(value "$name")
  track=$(value "${name}_track")
  key=$(value "${name}_packaged_key")
  [[ "$pin" =~ @sha256:[0-9a-f]{64}$ ]] || { echo "::error::third-party.toml: $name is not pinned by digest"; exit 1; }
  [ -n "$track" ] || { echo "::error::third-party.toml: no ${name}_track (the tag the pin follows)"; exit 1; }
  [ "$(repo "$track")" = "$(repo "$pin")" ] \
    || { echo "::error::third-party.toml: ${name}_track ($track) is not the repository of $name ($pin)"; exit 1; }
  pin_digest="${pin##*@}"
  track_digest=$("$crane" digest "$track")

  for arch in amd64 arm64; do
    base="$work/$name.$arch"
    scan "$pin" "$arch" "$base.json"
    findings "$base.json" > "$base.tsv"
    while IFS=$'\t' read -r target rule; do
      if [ -n "$key" ] && [ "$target" = "$key" ] && [ "$rule" = private-key ]; then continue; fi
      echo "::error::$name ($arch): secret $rule in $target ($pin)"
      failed=1
    done < <(jq -r '.Results[]? | .Target as $t | .Secrets[]? | [$t, .RuleID] | @tsv' "$base.json")

    # The newer image of the followed tag: a finding it no longer has means the pin must move.
    : > "$base.track.tsv"
    if [ "$track_digest" != "$pin_digest" ]; then
      scan "${track%:*}@$track_digest" "$arch" "$base.track.json"
      findings "$base.track.json" > "$base.track.tsv"
    fi
    while IFS=$'\t' read -r id pkg installed fixed sev; do
      if [ "$track_digest" != "$pin_digest" ] && ! grep -qxF "$id"$'\t'"$pkg" < <(cut -f1,2 "$base.track.tsv"); then
        echo "::error::$name ($arch): $sev $id in $pkg is fixed in $track ($track_digest): move the pin in deploy/images/third-party.toml"
        failed=1
        continue
      fi
      case "$id" in
        CVE-*) url="https://www.cve.org/CVERecord?id=$id" ;;
        GHSA-*) url="https://github.com/advisories/$id" ;;
        *) url=$(jq -r --arg id "$id" 'first(.Results[]?.Vulnerabilities[]? | select(.VulnerabilityID == $id) | .PrimaryURL) // ""' "$base.json") ;;
      esac
      printf '%s\t%s\t%s\t%s\t%s\t[%s](%s)\t%s\n' "$name" "$sev" "$pkg" "$installed" "$([ "$fixed" = - ] && echo "no fix yet" || echo "$fixed")" "$id" "$url" "$arch" \
        >> "$work/known"
    done < "$base.tsv"
  done
done

if [ -s "$work/known" ]; then
  {
    echo "## Known issues in third-party images"
    echo
    echo "The compose form references these images as their publishers ship them. At release time, the newest image"
    echo "of each followed tag still has the issues below: some are fixed in the named package versions, which the"
    echo "publishers have not shipped in an image yet, and some have no fix yet."
    echo
    echo "| Image | Severity | Package | Installed | Fixed in | Advisory | Architectures |"
    echo "|---|---|---|---|---|---|---|"
    # One row per finding, its architectures joined; CRITICAL first.
    sort -u "$work/known" \
      | awk -F'\t' '{ k = $1 FS $2 FS $3 FS $4 FS $5 FS $6; if (k in a) a[k] = a[k] ", " $7; else { a[k] = $7; o[++n] = k } }
          END { for (i = 1; i <= n; i++) { split(o[i], f, FS); print (f[2] == "CRITICAL" ? 0 : 1) "\t| " f[1] " | " f[2] " | " f[3] " | " f[4] " | " f[5] " | " f[6] " | " a[o[i]] " |" } }' \
      | sort -s -t$'\t' -k1,1 | cut -f2-
  } > "$out"
else
  : > "$out"
fi
exit "$failed"
