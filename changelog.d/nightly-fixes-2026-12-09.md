- Internal: CI's docs, precheck and cargo-deny steps run in their own `rust-docs` job beside `rust`, so the nightly's
  Rust job stays inside its 30 minutes on a loaded runner; the console e2e test of Back held by a write waits for
  the edit to reach the editor before it goes back (nightly 2026-12-09).
