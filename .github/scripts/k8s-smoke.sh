#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# The KrishivCompute smoke test against a live cluster (and the GitHub-hosted `kubernetes` workflow): the generated CRD
# applies with no warning, a sample object is accepted by its schema, and the Pod and Service
# `krishiv-operator::pod::build` makes for it pass the API server's validation and Pod Security `restricted` (a
# server-side dry run: no image is pulled, nothing runs).
#
# Needs kubectl on PATH, KUBECONFIG naming a cluster this run may write to, and cargo. Uses a namespace of its own
# (removed at the end); the CRD is cluster-wide and stays.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
ns="krishiv-smoke-$$"
tmp="$(mktemp -d)"
trap 'kubectl delete namespace "$ns" --wait=false >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT

step() { printf '== %s\n' "$*"; }

step "CRD: server-side apply, no warnings"
kubectl apply --server-side --force-conflicts --field-manager=krishiv-smoke \
  -f "$root/charts/krishiv-crds/files/krishivcomputes.yaml" 2>"$tmp/crd.err"
if grep -i warning "$tmp/crd.err"; then
  echo "the CRD draws warnings" >&2
  exit 1
fi
kubectl wait --for=condition=Established crd/krishivcomputes.compute.krishiv.ai --timeout=60s

step "namespace $ns enforcing Pod Security restricted"
kubectl create namespace "$ns"
kubectl label namespace "$ns" pod-security.kubernetes.io/enforce=restricted \
  pod-security.kubernetes.io/enforce-version=latest

# Built once: every `cargo run` would wait for a build slot again.
cargo build -q --locked -p krishiv-operator --example render_member
render="${CARGO_TARGET_DIR:-$root/target}/debug/examples/render_member"

for env in "" 1073741824; do
  step "member${env:+ with a ${env}-byte environment}: object created, Pod and Service dry-run"
  KRISHIV_SMOKE_NAMESPACE="$ns" KRISHIV_SMOKE_ENV_BYTES="$env" "$render" >"$tmp/list.json"
  jq '.items[0]' "$tmp/list.json" >"$tmp/object.json"
  kubectl apply -f "$tmp/object.json" 2>"$tmp/obj.err" || { cat "$tmp/obj.err" >&2; exit 1; }
  uid="$(kubectl -n "$ns" get krishivcompute m-smoke -o jsonpath='{.metadata.uid}')"
  KRISHIV_SMOKE_UID="$uid" KRISHIV_SMOKE_NAMESPACE="$ns" KRISHIV_SMOKE_ENV_BYTES="$env" "$render" >"$tmp/list.json"
  jq '{apiVersion: "v1", kind: "List", items: .items[1:]}' "$tmp/list.json" >"$tmp/member.json"
  # Pod Security answers a refusal with a warning on a dry run of a namespace's enforce level: fail on any.
  kubectl apply --dry-run=server -f "$tmp/member.json" 2>"$tmp/member.err"
  if grep -i -e warning -e forbidden "$tmp/member.err"; then
    echo "the Pod or Service is refused or warned about" >&2
    exit 1
  fi
  kubectl -n "$ns" delete krishivcompute m-smoke --wait=true >/dev/null
done

step "a spec the schema refuses (workers > 0) is refused"
jq '.spec.workers = 1' "$tmp/object.json" >"$tmp/bad.json"
if kubectl apply -f "$tmp/bad.json" 2>"$tmp/bad.err"; then
  echo "workers = 1 was accepted" >&2
  exit 1
fi
grep -q "spec.workers" "$tmp/bad.err"

step "a cpuMillis over u32 (what the operator reads) is refused"
jq '.spec.size.cpuMillis = 4294967296' "$tmp/object.json" >"$tmp/bad.json"
if kubectl apply -f "$tmp/bad.json" 2>"$tmp/bad.err"; then
  echo "cpuMillis = 4294967296 was accepted" >&2
  exit 1
fi
grep -q "spec.size.cpuMillis" "$tmp/bad.err"

step "ok"
