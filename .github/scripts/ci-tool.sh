#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Puts one pinned CI tool on vps2 and prints its path. A release archive is downloaded once per version into the runner user's cache, but the
# cache is not trusted: every job on vps2 runs PR code as the same user and could swap a cached file. So on every use the archive is copied into
# the job's own temporary folder, checked there against the SHA-256 below (the digest GitHub shows for the release asset, or, where the release
# shows none, a second source named at the tool: taiki-e/install-action's manifest for taplo), and unpacked there. A tool with no release
# binary is built with `cargo install --locked` at an exact version into the job's temporary folder with its own CARGO_HOME, so no cached
# build or registry source is reused. Renovate moves the versions; a new version needs its digest here in the same PR.
# What this does not do: a PR job on vps2 runs as the same user as every other job and can still change the runner install itself, or a later
# job's files while it runs. That is the trust boundary accepted for the private phase (only the two authors' PRs run on vps2); the check stops a
# poisoned cache, not a hostile job. Usage: ci-tool.sh
# <gitleaks|typos|osv-scanner|scorecard|trivy|hadolint|kube-linter|syft|cosign|crane|cargo-machete|cargo-deny|cargo-nextest|uv|shellcheck|taplo|tpchgen-cli>
set -euo pipefail

tool="${1:?usage: ci-tool.sh <tool>}"
# The same folder the setup action picks, so a job that skipped the setup action shares its tool cache.
cache="${KRISHIV_CI_CACHE:-${RUNNER_TOOL_CACHE:-$HOME/.cache}/krishiv-platform-ci}/tools"
# The job's own folder: the runner empties RUNNER_TEMP after each job. Outside Actions, a new folder per call.
if [ -n "${RUNNER_TEMP:-}" ]; then
  work="$RUNNER_TEMP/krishiv-ci-tools"
else
  work=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-ci-tools.XXXXXX")
fi

# version url sha256 (archive member = the tool's name). Renovate moves `v=`; the SHA-256 is set by hand in the same
# PR (from the release page), and a mismatch fails the install.
release() {
  local v
  case "$1" in
    gitleaks)
      # renovate: datasource=github-releases depName=gitleaks/gitleaks
      v=8.30.1
      echo "$v https://github.com/gitleaks/gitleaks/releases/download/v$v/gitleaks_${v}_linux_x64.tar.gz 551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb" ;;
    typos)
      # renovate: datasource=github-releases depName=crate-ci/typos
      v=1.53.0
      echo "$v https://github.com/crate-ci/typos/releases/download/v$v/typos-v$v-x86_64-unknown-linux-musl.tar.gz e9f7ad767336661a22b4977e929bdb8fef3d3d1ddb630e0cace651058e762681" ;;
    osv-scanner)
      # renovate: datasource=github-releases depName=google/osv-scanner
      v=2.7.1
      echo "$v https://github.com/google/osv-scanner/releases/download/v$v/osv-scanner_linux_amd64 fb7dab19a8bd9bbe5c3189f09d4b7ee1820c9553a23bac202648a56efd2f6ee8" ;;
    scorecard)
      # The OpenSSF Scorecard command-line tool: the release's scan runs it on the tag's commit, because the
      # scorecard-action refuses every ref but the default branch (options.go: errOnlyDefaultBranchSupported).
      # renovate: datasource=github-releases depName=ossf/scorecard
      v=5.7.0
      echo "$v https://github.com/ossf/scorecard/releases/download/v$v/scorecard_${v}_linux_amd64.tar.gz 3b08ec0a8681806c3e744ec9210742a502c7d66f06f25523b70f7128738235d3" ;;
    trivy)
      # renovate: datasource=github-releases depName=aquasecurity/trivy
      v=0.77.0
      echo "$v https://github.com/aquasecurity/trivy/releases/download/v$v/trivy_${v}_Linux-64bit.tar.gz c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6" ;;
    hadolint)
      # renovate: datasource=github-releases depName=hadolint/hadolint
      v=2.16.1
      echo "$v https://github.com/hadolint/hadolint/releases/download/v$v/hadolint-linux-x86_64 a61d39d96e6567f80066a978f37374116392ebae7024f1e09130eb1c96402244" ;;
    kube-linter)
      # renovate: datasource=github-releases depName=stackrox/kube-linter
      v=0.8.3
      echo "$v https://github.com/stackrox/kube-linter/releases/download/v$v/kube-linter-linux 618d299a3e2839c8ca9d86fce0db617be0fba41f0fecbbbfb7fbf1c04299fae1" ;;
    syft)
      # renovate: datasource=github-releases depName=anchore/syft
      v=1.57.2
      echo "$v https://github.com/anchore/syft/releases/download/v$v/syft_${v}_linux_amd64.tar.gz ad92bd3ec1b94a3df01d4d0aec199afa9c42b72e86da436ff5f837914d32706b" ;;
    cosign)
      # renovate: datasource=github-releases depName=sigstore/cosign
      v=3.1.6
      echo "$v https://github.com/sigstore/cosign/releases/download/v$v/cosign-linux-amd64 318a99ade4156a0c4113aa983b46c0a0830fa7896a096c63121ee47b610a94c6" ;;
    crane)
      # renovate: datasource=github-releases depName=google/go-containerregistry
      v=0.22.1
      echo "$v https://github.com/google/go-containerregistry/releases/download/v$v/go-containerregistry_Linux_x86_64.tar.gz 0ab7a1d6932a213aed964ce97666c3077fe691c8606413674a8b3e0b9ec4cda0" ;;
    shellcheck)
      # renovate: datasource=github-releases depName=koalaman/shellcheck
      v=0.12.0
      echo "$v https://github.com/koalaman/shellcheck/releases/download/v$v/shellcheck-v$v.linux.x86_64.tar.gz 11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e" ;;
    cargo-deny)
      # renovate: datasource=crate depName=cargo-deny
      v=0.22.3
      echo "$v https://github.com/EmbarkStudios/cargo-deny/releases/download/$v/cargo-deny-$v-x86_64-unknown-linux-musl.tar.gz f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c" ;;
    cargo-nextest)
      # renovate: datasource=crate depName=cargo-nextest
      v=0.9.152
      echo "$v https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$v/cargo-nextest-$v-x86_64-unknown-linux-gnu.tar.gz d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a" ;;
    uv)
      # renovate: datasource=github-releases depName=astral-sh/uv
      v=0.13.14
      echo "$v https://github.com/astral-sh/uv/releases/download/$v/uv-x86_64-unknown-linux-gnu.tar.gz 7102a7a85acbd33cd847451ead0b1e955ce28029e17ddb6bcc2bbc35f8fa2595" ;;
    cargo-machete)
      # renovate: datasource=github-releases depName=bnjbvr/cargo-machete
      v=0.10.1
      echo "$v https://github.com/bnjbvr/cargo-machete/releases/download/v$v/cargo-machete-v$v-x86_64-unknown-linux-musl.tar.gz 785d381985140ffa172246d82089adeb7f2eb9c774d961c48f77a4494023afb5" ;;
    taplo)
      # A binary, not `cargo install`: the build waited for the machine's build slots until text-lint's time limit. The
      # release shows no digest for its files: this one is of the downloaded file, and equals the one that
      # taiki-e/install-action lists (manifests/taplo.json). Check a new version against that list too.
      # renovate: datasource=github-releases depName=tamasfe/taplo
      v=0.10.0
      echo "$v https://github.com/tamasfe/taplo/releases/download/$v/taplo-linux-x86_64.gz 8fe196b894ccf9072f98d4e1013a180306e17d244830b03986ee5e8eabeb6156" ;;
    *) return 1 ;;
  esac
}

# crate version (no release binary used, so built from crates.io with the lock file, per job)
crate() {
  case "$1" in
    tpchgen-cli)
      # The release's sample bundle: only the pin is read here, by sample-bundle.sh, which builds it in the pinned
      # Rust container (deploy/samples/build.sh, A6). Deterministic output, so a version bump changes the bundle's
      # SHA256SUMS and the image. renovate: datasource=crate depName=tpchgen-cli
      echo "tpchgen-cli 4.0.0" ;;
    *) return 1 ;;
  esac
}

if spec=$(release "$tool"); then
  read -r version url sha <<<"$spec"
  archive="$cache/$tool-$version.download"
  out="$work/$tool-$version"
  rm -rf "$out"
  mkdir -p "$out" "$cache"
  if [ ! -f "$archive" ] || ! echo "$sha  $archive" | sha256sum --check --status; then
    curl -fsSL --proto '=https' --connect-timeout 30 --retry 3 --retry-all-errors -o "$out/fetched" "$url"
    echo "$sha  $out/fetched" | sha256sum --check --quiet
    mv "$out/fetched" "$archive"
  fi
  # Check the copy that is unpacked, not the cached file, so nothing can change it between the check and the use.
  cp "$archive" "$out/download"
  echo "$sha  $out/download" | sha256sum --check --quiet
  case "$url" in
    *.tar.gz)
      mkdir "$out/x"
      tar -xzf "$out/download" -C "$out/x"
      found=$(find "$out/x" -type f -name "$tool" | head -n1)
      [ -n "$found" ] || { echo "ci-tool.sh: no $tool in the archive" >&2; exit 1; }
      mv "$found" "$out/$tool"
      rm -rf "$out/x" ;;
    *.gz) gzip -dc "$out/download" >"$out/$tool" ;;
    *) mv "$out/download" "$out/$tool" ;;
  esac
  rm -f "$out/download"
  chmod 755 "$out/$tool"
  echo "$out/$tool"
elif spec=$(crate "$tool"); then
  read -r name version <<<"$spec"
  root="$work/$tool-$version"
  if [ ! -x "$root/bin/$tool" ]; then
    CARGO_HOME="$root/cargo-home" cargo install --quiet --locked --root "$root" "$name@$version" >&2
  fi
  echo "$root/bin/$tool"
else
  echo "ci-tool.sh: unknown tool $tool" >&2
  exit 2
fi
