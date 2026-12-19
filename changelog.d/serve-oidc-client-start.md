- Changed: `platformd serve` checks `KRISHIV_PLATFORM_OIDC_SECRETS_DIR` before it connects to the database, so a wrong
  directory stops the start with nothing written.
- Changed: the single sign-on page and the compose file now describe `KRISHIV_EGRESS_CELL_RANGES`,
  `KRISHIV_EGRESS_PRIVATE_HOSTS` and `KRISHIV_PLATFORM_OIDC_SECRETS_DIR`, and say that a provider's certificate must come
  from a public certificate authority.
