#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds and pushes the image of one of the program sets below and prints its reference by digest: a multi-arch index
# of linux/amd64 and linux/arm64. release.yml's `images` job runs it. As platformd-image.sh, it compiles nothing
# and needs no Docker daemon: crane appends two layers to the same pinned distroless base.
# egress-proxy  /usr/local/bin/krishiv-egress-proxy (KRISHIV_SANDBOXES_DOCKER_PROXY_IMAGE and _PROXY_PROGRAM)
# sandbox-probe /opt/krishiv/{krishiv-sandboxd,krishiv-sandbox-files} (KRISHIV_SANDBOXES_DOCKER_PROBE_IMAGE; the two
#               paths are KRISHIV_SANDBOXES_DOCKER_AGENT and _HELPER)
# dataplane     /usr/local/bin/krishiv-dataplane (run it with --config <file>)
# collector     /usr/local/bin/krishiv-collector (a member pod's collector sidecar; configured by KRISHIV_COLLECTOR_*)
# operator      /usr/local/bin/krishiv-operator (the Helm chart runs it)
# router        /usr/local/bin/krishiv-router
# layer 0 the Debian security updates the base does not have yet (base-fixes.sh)
# layer 1 the programs (0755) and the license files in /usr/share/doc/krishiv-platform, owned by root
# config user 65532:65532, workdir /, entrypoint the first program, OCI labels. The backend sets the user, the
# entrypoint and the arguments itself (a probe runs as root, inside its container).
# Each architecture's image is pushed as `<repo>:<version>-<arch>` first; the index is `<repo>:<version>`.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> program-image.sh IMAGE REPO VERSION REVISION BIN_DIR
# IMAGE is a name of the list above. BIN_DIR holds <arch>/<program> for amd64 and arm64; the license files come from
# the working folder (the repository root). crane must already be logged in to the registry.
set -euo pipefail

name="${1:?usage: program-image.sh IMAGE REPO VERSION REVISION BIN_DIR}"
repo="${2:?repo}"
version="${3:?version}"
revision="${4:?revision}"
bin_dir="${5:?bin dir}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
base="gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa"
case "$name" in
  egress-proxy)
    folder=/usr/local/bin programs=(krishiv-egress-proxy) docs=(LICENSE LICENSE-APACHE NOTICE)
    license=AGPL-3.0-only description="Krishiv sandbox egress proxy" ;;
  sandbox-probe)
    # krishiv-sandboxd is an Apache-2.0 package (both programs), so no AGPL text goes with it.
    folder=/opt/krishiv programs=(krishiv-sandboxd krishiv-sandbox-files) docs=(LICENSE-APACHE NOTICE)
    license=Apache-2.0 description="Krishiv sandbox agent, for the backend's checks of a Docker Engine" ;;
  dataplane)
    folder=/usr/local/bin programs=(krishiv-dataplane) docs=(LICENSE LICENSE-APACHE NOTICE)
    license=AGPL-3.0-only description="Krishiv data plane" ;;
  collector)
    folder=/usr/local/bin programs=(krishiv-collector) docs=(LICENSE LICENSE-APACHE NOTICE)
    license=AGPL-3.0-only description="Krishiv compute records collector" ;;
  operator)
    folder=/usr/local/bin programs=(krishiv-operator) docs=(LICENSE LICENSE-APACHE NOTICE)
    license=AGPL-3.0-only description="Krishiv Kubernetes operator" ;;
  router)
    folder=/usr/local/bin programs=(krishiv-router) docs=(LICENSE LICENSE-APACHE NOTICE)
    license=AGPL-3.0-only description="Krishiv compute router" ;;
  *) echo "program-image.sh: no image '$name' (egress-proxy, sandbox-probe, dataplane, collector, operator or router)" >&2; exit 2 ;;
esac
program="$folder/${programs[0]}"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/program-image.XXXXXX")
trap 'rm -rf "$work"' EXIT
die() { echo "program-image.sh: $*" >&2; exit 1; }
# Only what crane says it pushed is read back, never a tag, which someone else may have moved.
pushed() { [[ "$1" =~ ^"$repo"@sha256:[0-9a-f]{64}$ ]] || die "crane printed '$1', not $repo@sha256:<digest>"; }
umask 022

manifests=() want=()
for arch in amd64 arm64; do
  root="$work/$arch/root"
  for p in "${programs[@]}"; do
    [ -f "$bin_dir/$arch/$p" ] || die "no $bin_dir/$arch/$p"
    install -D -m 0755 "$bin_dir/$arch/$p" "$root$folder/$p"
  done
  install -d -m 0755 "$root/usr/share/doc/krishiv-platform"
  install -m 0644 "${docs[@]}" "$root/usr/share/doc/krishiv-platform/"
  # Byte-stable for the same files. The top folders (usr, and opt for the probe) are plain words, split on purpose.
  # shellcheck disable=SC2046
  tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
    --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime -C "$root" -cf "$work/$arch/files.tar" $(ls -A "$root")

  "$(dirname "$0")/base-fixes.sh" "$base" "$arch" "$work/$arch/fixes.tar"

  ref="$repo:$version-$arch"
  appended=$("$crane" append --platform "linux/$arch" -b "$base" -f "$work/$arch/fixes.tar" -f "$work/$arch/files.tar" \
    -t "$ref")
  pushed "$appended"
  image=$("$crane" mutate "$appended" -t "$ref" --entrypoint "$program" --user 65532:65532 --workdir / \
    -l org.opencontainers.image.title="$name" \
    -l "org.opencontainers.image.description=$description" \
    -l org.opencontainers.image.source=https://github.com/KrishivAI/krishiv-platform \
    -l org.opencontainers.image.licenses="$license" \
    -l "org.opencontainers.image.version=$version" \
    -l "org.opencontainers.image.revision=$revision")
  pushed "$image"
  digest=${image#*@}
  # The pushed image is the architecture it claims, and its config is the one set above.
  config=$("$crane" config "$repo@$digest")
  [ "$(jq -r '.os + "/" + .architecture' <<<"$config")" = "linux/$arch" ] || die "$ref is not linux/$arch"
  [ "$(jq -c '[.config.Entrypoint, .config.User, .config.WorkingDir]' <<<"$config")" \
    = "[[\"$program\"],\"65532:65532\",\"/\"]" ] || die "$ref has the wrong entrypoint, user or workdir"
  manifests+=(-m "$image")
  want+=("$digest linux/$arch")
done

index=$("$crane" index append "${manifests[@]}" -t "$repo:$version")
pushed "$index"
# The index is exactly the images checked above, one per architecture.
jq -e --argjson want "$(printf '%s\n' "${want[@]}" | jq -R . | jq -sc 'sort')" \
  '(.manifests | length) == 2 and ([.manifests[] | .digest + " " + .platform.os + "/" + .platform.architecture] | sort) == $want' \
  <<<"$("$crane" manifest "$index")" > /dev/null || die "$index is not the index of the images checked above"
echo "$index"
