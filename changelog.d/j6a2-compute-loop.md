- Added: `platformd serve` runs the compute manager loop for the `local` backend when `KRISHIV_COMPUTES_LOCAL_ENGINE`
  names an engine binary (with `KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION`, `_ROOT`, `_PORTS`, `_ENGINE_MEMBER_ID`; optional `_HOST`,
  `_ADVERTISED_HOST`, `_CGROUP`, `_LOG_WRITER`; needs `KRISHIV_AUTHORITY_DIR`): a compute
  asked to start gets a `krishiv server` member with a server certificate of the install authority named after the
  member, the program trust, the platform's verification keys and a compute-internal token. Unset, no loop runs.
- Added: the `platform` issuer's ES256 signer (`krishiv_platform_identity::signer`, key file
  `platform-signer.json` in the authority directory, its public key published in `signing_keys`) and the
  compute-internal token mint.
- Added: the production readiness probe of `local` members (`local::AdminProbe`: admin.v1 `GetReadiness` and
  `GetVersion` over TLS, the member's certificate checked under its own name) and the admin.v1 client in
  `krishiv-platform-engine-client`.
