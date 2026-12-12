- Changed: an OIDC provider's `client_secret_ref` names `env:NAME` or `file:NAME` in the organization's namespace and is
  checked when the provider is added or changed.
- Added: `POST /api/v1/org/oidc-providers/{provider}:test` answers each check (discovery, key set) `ok` or a reason
  word. `platformd serve` gives it no OIDC client yet, so it answers `discovery: unreachable` until that wiring lands.
- Internal: the OIDC client (discovery and key set per issuer, `client_secret_basic` token exchange, the ID token's
  RS256/ES256 signature and claims checked) and `krishiv-platform-outbound` (checked address resolution, at most 3
  checked redirects, a deadline and a body limit); not used by `platformd serve` yet.
