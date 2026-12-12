- Added: a compute member's trust material carries a client trust anchor (`client-ca.pem`, beside its certificate,
  in the `local` and `docker` backends), and an engine setting value of `<client-ca>` reads as that file's path, so
  the compute manager can point `krishiv.auth.clientCa` at `platformd`'s program issuing certificate (HQ1-2). A
  member given no anchor keeps its stored trust version.
- Changed: for an out-of-tree backend (a breaking change to the backend extension point), `krishiv-platform-compute-backend`'s
  `TrustMaterial` gains the public field `client_ca_pem`, and `trust_version` takes it as a third argument. A spec
  whose engine setting names `<client-ca>` while the anchor is empty is refused by `validate` and `create` (the new
  `check_client_ca`).
