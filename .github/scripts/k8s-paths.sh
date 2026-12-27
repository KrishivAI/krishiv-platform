#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# k8s-paths.sh <base>: prints `true` when a chart or operator path (or a script of the Kubernetes tests, kubernetes.yml)
# differs between <base> and HEAD, else `false`: then a pull request runs those tests. They install platformd too, but a change
# to it or to the store is tested on the push to main and nightly. A failing git fails the script.
set -euo pipefail

base="${1:?usage: k8s-paths.sh <base commit>}"
changed=$(git diff --no-renames --name-only "$base" HEAD -- \
  charts crates/krishiv-operator crates/krishiv-platform-compute-kubernetes \
  .github/scripts/k8s-install.sh .github/scripts/k8s-smoke.sh .github/scripts/k8s-paths.sh .github/workflows/kubernetes.yml)
if [ -n "$changed" ]; then echo true; else echo false; fi
