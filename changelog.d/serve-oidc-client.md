- Added: `platformd serve`'s OIDC sign-in routes (`POST /api/v1/auth/oidc/{provider}:begin` and the callback) reach
  the organization's provider: discovery, the key set and the token exchange (`:begin` answered `503` for every
  provider before). An organization's providers are added through the provider admin routes, which `serve` does
  not mount yet (they answer `404`, `:test` included): until it does, an organization served by `platformd serve`
  has no provider to sign in with.
- Added: `KRISHIV_EGRESS_CELL_RANGES` (CIDR ranges the OIDC client never reaches, for any host),
  `KRISHIV_EGRESS_PRIVATE_HOSTS` (host names that may reach a private address, for an identity provider on a company
  network) and `KRISHIV_PLATFORM_OIDC_SECRETS_DIR` (the directory `file:NAME` client secrets are read from; `serve`
  refuses to start when it is set and is not a directory).
- Security: every request to a provider goes through `krishiv-platform-outbound`: `https` only, globally routable
  addresses only unless the host is named, the cell's ranges refused for every host, the checked address connected to.
