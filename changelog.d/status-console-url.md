- Fixed: `krishiv status --json` gives the address set in `KRISHIV_CONSOLE_URL` as `console`. It always gave
  `http://localhost:8470`, which answers `400` behind a reverse proxy.
