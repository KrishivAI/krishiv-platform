#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Installs both charts on a kind cluster and checks that what they install works: platformd answers `/readyz` against
# a migrated database, the operator refuses a compute whose image is off its allow-list, and an upgrade is refused
# while a compute's object of an older `platformd` is left. The images are made here from BIN_DIR's binaries under the
# names the chart gives them by default (`<images.registry>/<program>`), so only `images.tag` is set: a chart that names
# an image nobody builds fails here.
#
# usage: KIND_CLUSTER=<name> k8s-install.sh BIN_DIR
#   BIN_DIR       `platformd` and `krishiv-operator` for the cluster's architecture, built against glibc 2.36 or older
#                 (the images' base is Debian 12)
#   KIND_CLUSTER  a kind cluster made for this run. It gets cluster-wide objects and nothing is removed after: delete
#                 the cluster. A cluster that has one of the two namespaces already is refused.
# Needs docker, kind, kubectl and helm.
set -euo pipefail

bins="$(cd "${1:?usage: KIND_CLUSTER=<name> k8s-install.sh BIN_DIR}" && pwd)"
context="kind-${KIND_CLUSTER:?KIND_CLUSTER names the kind cluster made for this run}"
cd "$(dirname "$0")/../.."

base="gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa"
postgres="docker.io/library/postgres@$(sed -n 's/^base postgres@//p' deploy/images/postgres-packages.txt)"
tag=install-test
ns=krishiv
computes=krishiv-computes
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

step() { printf '== %s\n' "$*"; }
fail() { echo "k8s-install: $*" >&2; exit 1; }
k() { kubectl --context "$context" "$@"; }

for n in "$ns" "$computes"; do
  if k get namespace "$n" >/dev/null 2>&1; then fail "the cluster already has a namespace $n"; fi
done

step "images"
registry="$(sed -n 's/^  registry: //p' charts/krishiv/values.yaml)"
[ -n "$registry" ] || fail "charts/krishiv/values.yaml names no images.registry"
image() { # image NAME PROGRAM
  mkdir "$tmp/$1"
  cp "$bins/$2" "$tmp/$1/$2"
  chmod 755 "$tmp/$1/$2"
  docker build -q -t "$registry/$1:$tag" -f - "$tmp/$1" >/dev/null <<EOF
FROM $base
COPY $2 /usr/local/bin/$2
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/$2"]
EOF
  kind load docker-image --name "$KIND_CLUSTER" "$registry/$1:$tag"
}
image platformd platformd
image operator krishiv-operator

step "namespaces, the computes' one enforcing Pod Security restricted"
k create namespace "$ns"
k create namespace "$computes"
k label namespace "$computes" pod-security.kubernetes.io/enforce=restricted \
  pod-security.kubernetes.io/enforce-version=latest

step "PostgreSQL, its roles and the Secret of URLs"
password="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"
k -n "$ns" create secret generic postgres-admin --from-literal=password="$password" >/dev/null
k -n "$ns" apply -f - <<EOF
apiVersion: v1
kind: Pod
metadata: {name: postgres, labels: {app: postgres}}
spec:
  containers:
    - name: postgres
      image: $postgres
      env:
        - {name: POSTGRES_DB, value: krishiv}
        - name: POSTGRES_PASSWORD
          valueFrom: {secretKeyRef: {name: postgres-admin, key: password}}
      ports: [{containerPort: 5432}]
      # Over TCP: the image's first start listens on its socket only, before it is ready.
      readinessProbe: {exec: {command: [pg_isready, -h, 127.0.0.1, -U, postgres, -d, krishiv]}, periodSeconds: 2}
---
apiVersion: v1
kind: Service
metadata: {name: postgres}
spec: {selector: {app: postgres}, ports: [{port: 5432}]}
EOF
k -n "$ns" wait --for=condition=Ready pod/postgres --timeout=180s
cp crates/krishiv-platform-store/src/bootstrap_roles.sql "$tmp/roles.sql"
urls=()
for role in owner app xorg position housekeeping; do
  password="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"
  printf "ALTER ROLE krishiv_platform_%s PASSWORD '%s';\n" "$role" "$password" >>"$tmp/roles.sql"
  printf 'postgres://krishiv_platform_%s:%s@postgres:5432/krishiv' "$role" "$password" >"$tmp/$role"
  urls+=("--from-file=database_${role}_url=$tmp/$role")
done
echo 'ALTER DATABASE krishiv OWNER TO krishiv_platform_owner;' >>"$tmp/roles.sql"
k -n "$ns" exec -i postgres -- psql -q -1 -v ON_ERROR_STOP=1 -U postgres -d krishiv <"$tmp/roles.sql"
k -n "$ns" create secret generic krishiv-database "${urls[@]}"

step "platformd migrate"
k -n "$ns" apply -f - <<EOF
apiVersion: batch/v1
kind: Job
metadata: {name: migrate}
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: migrate
          image: $registry/platformd:$tag
          args: [migrate]
          env: [{name: KRISHIV_DATABASE_OWNER_URL_FILE, value: /run/secrets/krishiv/database_owner_url}]
          volumeMounts: [{name: database, mountPath: /run/secrets/krishiv, readOnly: true}]
      volumes: [{name: database, secret: {secretName: krishiv-database}}]
EOF
# `wait` takes one condition: a failed Job would only run into the time limit.
for _ in $(seq 120); do
  state="$(k -n "$ns" get job migrate -o jsonpath='{.status.conditions[?(@.status=="True")].type}')"
  case "$state" in *Complete* | *Failed*) break ;; esac
  sleep 1
done
case "$state" in
  *Complete*) ;;
  *) k -n "$ns" logs job/migrate >&2 || true; fail "the migration did not finish: ${state:-still running}" ;;
esac

step "the charts"
helm --kube-context "$context" install krishiv-crds charts/krishiv-crds -n "$ns" --wait
k wait --for=condition=Established crd/krishivcomputes.compute.krishiv.ai --timeout=60s
# A stand-in for the engine's definition of KrishivCluster, at the revision the chart asks for: no release of the engine
# has its chart of definitions yet. This run makes no KrishivCluster, so it says nothing about the real definition.
revision="$(sed -n '/define "krishiv.clusterCrdRevision"/{n;p;}' charts/krishiv/templates/_helpers.tpl)"
[ -n "$revision" ] || fail "the chart names no revision for KrishivCluster"
k apply -f - <<EOF
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata:
  name: krishivclusters.cluster.krishiv.ai
  annotations: {krishiv.ai/crd-revision: "$revision"}
spec:
  group: cluster.krishiv.ai
  scope: Namespaced
  names: {kind: KrishivCluster, plural: krishivclusters, singular: krishivcluster}
  versions:
    - name: v1alpha1
      served: true
      storage: true
      schema:
        openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}
EOF
k wait --for=condition=Established crd/krishivclusters.cluster.krishiv.ai --timeout=60s
# `--wait` holds until platformd's readiness probe (`/readyz`) passes and the operator runs.
if ! helm --kube-context "$context" install krishiv charts/krishiv -n "$ns" --wait --timeout 4m \
  --set images.tag="$tag" --set installId=install-test --set platformd.consoleUrl=https://console.example \
  --set platformd.allowPlainHttpInCluster=true; then
  k -n "$ns" describe pods >&2 || true
  k -n "$ns" logs deployment/krishiv-platformd --tail=50 >&2 || true
  k -n "$ns" logs deployment/krishiv-operator --tail=50 >&2 || true
  fail "the chart did not install"
fi

step "the operator refuses an image off its allow-list and makes no Pod"
k -n "$computes" apply -f - <<EOF
apiVersion: compute.krishiv.ai/v1alpha1
kind: KrishivCompute
metadata:
  name: m-foreign
  labels: {krishiv.ai/install: install-test, krishiv.ai/member: mem_foreign}
spec:
  memberId: mem_foreign
  image: registry.example/engine:0.4.0@sha256:$(printf '0%.0s' {1..64})
  sparkVersion: "4.2"
  workers: 0
  size: {cpuMillis: 100, memoryBytes: 134217728, ephemeralStorageBytes: 134217728}
  engineConfigRef: m-foreign-cfg
  trust: {materialRef: m-foreign-trust, memberTokenRef: m-foreign-tok, collectorTokenRef: m-foreign-coltok}
  drainGraceSeconds: 30
EOF
k -n "$computes" wait --for=jsonpath='{.status.phase}'=Refused krishivcompute/m-foreign --timeout=60s \
  || { k -n "$ns" logs deployment/krishiv-operator --tail=50 >&2; fail "the operator did not refuse the object"; }
reason="$(k -n "$computes" get krishivcompute m-foreign \
  -o jsonpath='{.status.conditions[?(@.type=="SpecAccepted")].reason}')"
[ "$reason" = ImageNotAllowed ] || fail "refused with reason '$reason', not ImageNotAllowed"
[ -z "$(k -n "$computes" get pods -o name)" ] || fail "the refused compute has a Pod"

step "an upgrade is refused while an older platformd's KrishivCompute is left, and only then"
upgrade() { helm --kube-context "$context" upgrade krishiv charts/krishiv -n "$ns" --reuse-values --dry-run=server; }
upgrade >/dev/null || fail "an object made by hand stops the upgrade"
# As an older platformd labelled it: the install label holds its organization's id, not the chart's installId.
k -n "$computes" label --overwrite krishivcompute m-foreign krishiv.ai/compute=cmp_foreign \
  krishiv.ai/install=0197f3a0-0000-7000-8000-000000000001
if upgrade >/dev/null 2>"$tmp/upgrade.err"; then fail "the upgrade was not refused"; fi
grep -q 'cannot stop: m-foreign' "$tmp/upgrade.err" \
  || { cat "$tmp/upgrade.err" >&2; fail "the upgrade failed for another reason"; }

step "nothing restarted"
restarts="$(k -n "$ns" get pods -l app.kubernetes.io/instance=krishiv \
  -o jsonpath='{range .items[*]}{.metadata.name}={.status.containerStatuses[0].restartCount} {end}')"
echo "$restarts"
[ "$(wc -w <<<"$restarts")" = 2 ] || fail "expected platformd's and the operator's Pod"
case "$restarts" in *=[1-9]*) k -n "$ns" logs -l app.kubernetes.io/instance=krishiv --previous >&2 || true
  fail "a Pod restarted" ;; esac
step "ok"
