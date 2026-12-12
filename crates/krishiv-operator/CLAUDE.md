# krishiv-operator

Layer 4, a program of its own (`design/platform-specs/computes.md` §5.2; #190 K1.2). It owns only the
`KrishivCompute` kind (OD2), whose types live in `krishiv-platform-compute-kubernetes::crd`. It never connects to
Postgres, holds no credential and has no right on Secrets (walls TA3.8 (a), (c) in `xtask/layers.toml`; the chart's
Role is checked by `krishiv-platform-compute-kubernetes/tests/chart.rs`).

- `src/config.rs` the `[operator]` TOML the `krishiv` chart's ConfigMap writes: `install_id`, `image_prefixes`
  (each ends with `/`), `fetch_image` (itself under a prefix). Unknown keys are refused.
- `src/admit.rs` the first step of a reconcile: `NotMine` (install label), `Refuse` (`ImageNotAllowed`) or `Accept`.
- Later steps: the Pod and Service builder, the reconcile loop over kube-rs, the binary `--config <file>`.
