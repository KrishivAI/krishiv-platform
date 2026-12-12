- Added: `platformd serve` serves the compute-internal listener when `KRISHIV_LISTEN_COMPUTE_INTERNAL` names a
  loopback address (unset: none; any other address stops the start). It speaks plain HTTP, because the server
  certificate the internal listeners are to present is not built yet. It holds the Iceberg REST catalog under
  `/internal/compute/v1/iceberg`, for a member's engine calling with its own compute-internal token and naming the
  statement's owner in `x-krishiv-act-as-user`. It is closed (`401` `NotAuthorizedException` for every request, the
  cause logged under the support id) until the production token verifier lands. A member's engine setting may name
  the listener's address as `<compute-internal-url>`: the `local` and `docker` backends put in the address they
  were given, and refuse a setting that names it when they were given none (a `docker` member cannot reach the
  loopback-only listener until it serves TLS).
- Added: a `local` member declares its workspace's catalogs (Iceberg REST through the compute-internal listener,
  the workspace's managed folder as its only allowed local root) when `KRISHIV_COMPUTES_LOCAL_ENGINE_CATALOGS=true`
  says its engine takes those settings, the compute-internal listener is set and `KRISHIV_STORAGE_ROOT` is set.
  Unset or `false`, members declare none, so an older engine still starts. The workspace's folder is made before
  the member starts. A `KRISHIV_STORAGE_ROOT` folder may no longer hold `,`, `<` or `>`.
