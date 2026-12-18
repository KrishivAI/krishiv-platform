#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for third-party-scan.sh with a stand-in trivy and crane (no network): what fails the release, what becomes a
# known issue, the packaged key, the track's repository and the per-architecture rows; and that the committed
# third-party.toml is one the script accepts. `postgres` is only the name of a second image here: the script scans
# what the file names. CI runs it in the policy job.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/third-party-scan.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0

pin_pg="postgres@sha256:$(printf 'a%.0s' {1..64})"
new_pg="sha256:$(printf 'b%.0s' {1..64})"
pin_minio="cgr.dev/chainguard/minio@sha256:$(printf 'c%.0s' {1..64})"

# The stand-ins: crane prints the digest of a tag from $dir/tags/<tag with / and : as _>; trivy writes the
# fixture $dir/fix/<digest's first 4 hex>-<arch>.json (or an empty result) to its -o file.
mkdir -p "$dir/bin" "$dir/tags" "$dir/fix"
cat > "$dir/bin/crane" <<EOF
#!/usr/bin/env bash
[ "\$1" = digest ] || exit 2
t=\$2; cat "$dir/tags/\${t//[\/:]/_}"
EOF
cat > "$dir/bin/trivy" <<EOF
#!/usr/bin/env bash
out= arch= img=
while [ \$# -gt 0 ]; do
  case "\$1" in -o) out=\$2; shift ;; --platform) arch=\${2#linux/}; shift ;; *) img=\$1 ;; esac
  shift
done
d=\${img##*@sha256:}; f="$dir/fix/\${d:0:4}-\$arch.json"
if [ -f "\$f" ]; then cp "\$f" "\$out"; else echo '{"Results":[]}' > "\$out"; fi
EOF
chmod +x "$dir/bin/crane" "$dir/bin/trivy"

vuln() { printf '{"VulnerabilityID":"%s","PkgName":"%s","InstalledVersion":"1","FixedVersion":"%s","Severity":"%s"}' "$@"; }
secret() { printf '{"Target":"%s","Secrets":[{"RuleID":"%s"}]}' "$1" "$2"; }
fixture() { # name arch vuln-json... ; a result list with one target holding the given vulnerabilities
  local f="$dir/fix/$1-$2.json"; shift 2
  local v; v=$(IFS=,; echo "$*")
  echo "{\"Results\":[{\"Target\":\"img\",\"Vulnerabilities\":[$v]}]}" > "$f"
}
add_secret() { # fixture-file target rule
  jq --argjson s "$(secret "$2" "$3")" '.Results += [$s]' "$1" > "$1.new" && mv "$1.new" "$1"
}
toml() { # postgres-pin postgres-track [packaged-key]
  {
    echo "postgres = \"$1\""
    echo "minio = \"$pin_minio\""
    echo "postgres_track = \"$2\""
    echo 'minio_track = "cgr.dev/chainguard/minio:latest"'
    [ -z "${3:-}" ] || echo "postgres_packaged_key = \"$3\""
  } > "$dir/third-party.toml"
}
tags() { # postgres:16 digest
  echo "$1" > "$dir/tags/postgres_16"
  echo "sha256:$(printf 'c%.0s' {1..64})" > "$dir/tags/cgr.dev_chainguard_minio_latest"
}
run() { # LABEL WANT_EXIT
  local got=0
  CRANE="$dir/bin/crane" TRIVY="$dir/bin/trivy" THIRD_PARTY_TOML="$dir/third-party.toml" TMPDIR="$dir" \
    "$script" "$dir/out.md" > "$dir/log" 2>&1 || got=$?
  if [ "$got" != "$2" ]; then echo "FAIL $1: exit $got, want $2"; cat "$dir/log"; fails=$((fails + 1)); fi
}
has() { # LABEL PATTERN: out.md has a line matching PATTERN
  grep -qF -- "$2" "$dir/out.md" || { echo "FAIL $1: no line with: $2"; cat "$dir/out.md"; fails=$((fails + 1)); }
}

# 1. The pin is the newest image: an unfixed CRITICAL, an unfixed HIGH and a fixed HIGH are known issues, CRITICAL
#    first; the packaged key passes; a finding on one architecture names only it.
rm -f "$dir"/fix/*
fixture aaaa amd64 "$(vuln CVE-1 libx '' CRITICAL)" "$(vuln CVE-2 liby '' HIGH)" "$(vuln CVE-3 libz 2 HIGH)"
fixture aaaa arm64 "$(vuln CVE-1 libx '' CRITICAL)" "$(vuln CVE-2 liby '' HIGH)"
add_secret "$dir/fix/aaaa-amd64.json" /etc/ssl/private/ssl-cert-snakeoil.key private-key
toml "$pin_pg" postgres:16 /etc/ssl/private/ssl-cert-snakeoil.key
tags "sha256:$(printf 'a%.0s' {1..64})"
run newest 0
has newest '| postgres | CRITICAL | libx | 1 | no fix yet | [CVE-1](https://www.cve.org/CVERecord?id=CVE-1) | amd64, arm64 |'
has newest '| postgres | HIGH | liby | 1 | no fix yet | [CVE-2](https://www.cve.org/CVERecord?id=CVE-2) | amd64, arm64 |'
has newest '| postgres | HIGH | libz | 1 | 2 | [CVE-3](https://www.cve.org/CVERecord?id=CVE-3) | amd64 |'
[ "$(grep -m1 '^| postgres' "$dir/out.md" | cut -d'|' -f3)" = " CRITICAL " ] || { echo "FAIL newest: CRITICAL not first"; fails=$((fails + 1)); }

# 2. The key without a packaged_key line, or another secret, fails.
toml "$pin_pg" postgres:16
run no-packaged-key 1
toml "$pin_pg" postgres:16 /etc/ssl/private/ssl-cert-snakeoil.key
add_secret "$dir/fix/aaaa-arm64.json" /root/.aws/credentials aws-secret-access-key
run other-secret 1

# 3. The tag's newer image no longer has a CRITICAL (or a HIGH without a fix in a package): the pin must move.
rm -f "$dir"/fix/*
fixture aaaa amd64 "$(vuln CVE-1 libx 2 CRITICAL)" "$(vuln CVE-2 liby '' HIGH)"
fixture bbbb amd64 "$(vuln CVE-2 liby '' HIGH)"
toml "$pin_pg" postgres:16
tags "$new_pg"
run newer-fixes-critical 1
grep -q 'CRITICAL CVE-1 in libx is fixed in postgres:16' "$dir/log" || { echo "FAIL newer-fixes-critical: message"; fails=$((fails + 1)); }
fixture bbbb amd64 "$(vuln CVE-1 libx 2 CRITICAL)"
run newer-fixes-unfixed-high 1
fixture bbbb amd64 "$(vuln CVE-1 libx 2 CRITICAL)" "$(vuln CVE-2 liby '' HIGH)"
run newer-has-both 0

# 4. A track in another repository, or a pin by tag, is refused.
toml "$pin_pg" bitnami/postgresql:16
run other-repo 1
toml "postgres:16" postgres:16
run tag-pin 1
toml "docker.io/library/postgres@sha256:$(printf 'a%.0s' {1..64})" postgres:16
run long-form 0

# 5. Nothing found: OUT_MD is empty.
rm -f "$dir"/fix/*
toml "$pin_pg" postgres:16
tags "sha256:$(printf 'a%.0s' {1..64})"
run clean 0
[ ! -s "$dir/out.md" ] || { echo "FAIL clean: OUT_MD not empty"; fails=$((fails + 1)); }

# 6. A file that names no image is refused: a scan of nothing must not pass.
echo '# none' > "$dir/third-party.toml"
run no-image 1

# 7. The committed list: each image it names is scanned, so the script and the list cannot drift apart.
committed="$root/deploy/images/third-party.toml"
rm -f "$dir"/fix/*
cp "$committed" "$dir/third-party.toml"
names=$(sed -n 's/^\([a-z0-9-]*\) = .*/\1/p' "$committed")
[ -n "$names" ] || { echo "FAIL committed: no image"; fails=$((fails + 1)); }
for n in $names; do
  digest=$(sed -n "s/^$n = \".*@\(sha256:[0-9a-f]*\)\"\$/\1/p" "$committed")
  track=$(sed -n "s/^${n}_track = \"\(.*\)\"\$/\1/p" "$committed")
  echo "$digest" > "$dir/tags/${track//[\/:]/_}"
  hex=${digest#sha256:}
  fixture "${hex:0:4}" amd64 "$(vuln CVE-9 libx '' HIGH)"
done
run committed 0
for n in $names; do has "committed $n" "| $n | HIGH | libx |"; done

if [ "$fails" -ne 0 ]; then echo "third-party-scan-test: $fails failure(s)"; exit 1; fi
echo "third-party-scan-test: ok"
