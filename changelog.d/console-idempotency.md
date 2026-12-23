- Fixed: the console sends an `Idempotency-Key` on every operation the API marks, among them starting and stopping a
  compute, creating a workspace and purging an object, so a request the network repeats is done once. The list is
  written from `openapi.json` by `cargo xtask idempotency` and compared by the `generated` check.
