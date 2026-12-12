# krishiv-platform-compute-kubernetes

Layer 3 backend crate (TA3.6, TA2.14): the `kubernetes` compute backend of `design/platform-specs/computes.md`
§5.2 (T9 K1.2, krishiv-platform #190). One of the crates `xtask/layers.toml` lets use `kube` and `k8s-openapi`
(the operator is the other); no store, no `sqlx` (TA3.8 (c)). The interface crate never sees `kube` (TA2.14).

## Layout
- `src/crd.rs`: the `KrishivCompute` kind (`compute.krishiv.ai/v1alpha1`, TA2.5) with `spec` (written only by
  `platformd`, field manager `platformd`) and `status` (written only by the operator), the closed `Phase` list with
  its open reader, the condition types and K7's reason words. Shape: #190's design note, "Shapes".
- `src/names.rs`: object, Pod, Service, ConfigMap and Secret names of a member (`m-` + base32 of the member UUID).

## Rules
- `v1alpha1` changes are additive only, and no conversion webhook (TA2.6). The CRD is generated from these types
  into `charts/krishiv-crds/files/krishivcomputes.yaml` and compared by `tests/crd.rs`
  (`KRISHIV_PLATFORM_BLESS=1 cargo nextest run -p krishiv-platform-compute-kubernetes --test crd`); raise
  `CRD_REVISION` with every change to it.
- One member is one Pod with restart `Never`, made at most once per object (review F5 of b5dae41f4).

## Not here yet
- The `ComputeBackend` implementation, the `status` to `Observed` mapping (needs `Observed` additions in
  `krishiv-platform-compute-backend`: `Queued`, `cluster_stop`, `admitted_at`; `MemberSize` needs
  `local_disk_bytes`), the operator crate, the charts.
