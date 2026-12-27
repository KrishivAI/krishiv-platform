#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# k8s-paths.sh <base>: prints `true` when a path the Kubernetes tests (kubernetes.yml) depend on differs between <base>
# and HEAD, else `false`. A failing git fails the script.
set -euo pipefail

base="${1:?usage: k8s-paths.sh <base commit>}"
changed=$(git diff --no-renames --name-only "$base" HEAD -- \
  charts crates/krishiv-operator crates/krishiv-platform-compute-kubernetes crates/platformd \
  crates/krishiv-platform-store/migrations crates/krishiv-platform-store/src/bootstrap_roles.sql \
  deploy/images/postgres-packages.txt .github/scripts/k8s-install.sh .github/scripts/k8s-smoke.sh \
  .github/scripts/k8s-paths.sh .github/workflows/kubernetes.yml)
if [ -n "$changed" ]; then echo true; else echo false; fi
