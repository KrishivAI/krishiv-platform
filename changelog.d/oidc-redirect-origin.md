- Fixed: the OIDC sign-in's `redirect_uri` starts with the configured console address (`KRISHIV_CONSOLE_URL`,
  scheme and port included) instead of always `https://<host>`, so a provider registered with the console's
  callback address (for example `http://localhost:8470/api/v1/auth/oidc/{provider}/callback`) accepts it.
