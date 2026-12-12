- Added: `platformd serve` signs people in: the setup link, password and OIDC sign-in routes, sign-out and the
  caller's own sessions and tokens are served, every request is authenticated by its session cookie or bearer
  token, and the minimal access decision (organization admin and workspace roles) replaces the refuse-all check.
  A browser session's change is admitted only from the console's origin, `KRISHIV_CONSOLE_URL` (default
  `http://localhost:8470`, the compose install's); set it to the address people open the console at.
