# krishiv-operator

Layer 4, a program of its own (`design/platform-specs/computes.md` §5.2; #190 K1.2). It owns only the
`KrishivCompute` kind (OD2), whose types live in `krishiv-platform-compute-kubernetes::crd`. It never connects to
Postgres, holds no credential and has no right on Secrets (walls TA3.8 (a), (c) in `xtask/layers.toml`; the chart's
Role is checked by `krishiv-platform-compute-kubernetes/tests/chart.rs`).

- `src/config.rs` the `[operator]` TOML the `krishiv` chart's ConfigMap writes: `install_id`, `namespace` (the
  compute namespace it watches), `image_prefixes` (each ends with `/`), `operator_image` (its own image, which the
  fetch init container runs as `krishiv-operator fetch`) and `collector_image` (both under a prefix),
  `engine_min_version`, optional `fetch_max_entries` (default 500,000). Unknown keys are refused.
- `src/admit.rs` the first step of a reconcile: `NotMine` (install label or namespace), `Refuse` (`ImageNotAllowed`,
  `MemberLabelMismatch`) or `Accept`.
- `src/settings.rs` the member's `engineConfigRef` ConfigMap as `--conf` arguments, fail closed (`EngineTooOld`,
  `EngineConfigMissing`, `EngineConfigInvalid`); the image's version is its tag (`repo:<version>@sha256:<digest>`).
- `src/pod.rs` the one Pod (restart `Never`) and one Service of an object; pure.
- `src/reconcile.rs` one pass of one object, pure: the new `status` and the one call (D1); `after_create` maps the
  create's answer. Only an engine's own exit is `EngineExited`.
- `examples/render_member.rs` the sample object, Pod and Service the kind smoke test (`.github/scripts/k8s-smoke.sh`)
  dry-runs.
- Later steps: the reconcile loop over kube-rs (one decode per object, so a bad object is reported alone), a Lease,
  the binary `--config <file>`, the `fetch` subcommand, the member's NetworkPolicy.
