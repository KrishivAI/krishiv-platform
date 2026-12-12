- Added: the install authority (`krishiv_platform_identity::authority`): a P-256 root, a program issuing key and a
  server-certificate key in one owner-only file, `platformd`'s 24-hour program certificate (SPIFFE URI SAN, client
  auth only, renewed at 12 hours, its key never written down) and the member trust lines (engine role `operator`,
  its one impersonation group). `platformd serve` reads it from `KRISHIV_AUTHORITY_DIR` (optional): the first start
  or first use after `init` makes it; the install keeps the root's SHA-256 in `install_settings` (never aged out),
  set in the same transaction as the `install_authority.create` install record; once kept a missing file (`install_authority_missing`) or another root (`install_authority_mismatch`) stops
  the start, nothing is made; a file that does not read (`install_authority_unreadable`) or whose issuing
  certificate has expired (`install_authority_expired`) is never replaced.
