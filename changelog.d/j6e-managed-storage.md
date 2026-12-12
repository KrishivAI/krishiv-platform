- Added: managed storage on a folder. `platformd serve` reads `KRISHIV_STORAGE_ROOT` (a `file://` folder, made
  `0700` when absent; a symbolic link, a file, a folder open to its group or other users, or an `s3://` root stops
  the start) and the Iceberg catalog then creates and commits tables under `<root>o/<org>/w/<ws>/`, create-only,
  never following a symbolic link below the root. Each commit rechecks, in its transaction, the caller's principal
  and organization, the personal schemas it writes, and the bearer token it was sent with, once, before its
  writes: a token revoked or expired by then is refused `401` (`KRISHIV_TOKEN_REVOKED`), and a revoke that comes
  after that check waits for the commit to end. A token that expires after the check does not stop the commit. Unset, every commit is refused as before and the start logs it.
  Compose sets `file:///var/lib/krishiv/lake/` on the platformd volume.
- Added: the console's "Load sample data" works on a server with managed storage. `platformd serve` reads
  `KRISHIV_SAMPLES_DIR` (the folder `deploy/samples/build.sh` makes; it must open, and needs
  `KRISHIV_STORAGE_ROOT`, or the start stops), serves `POST /api/v1/w/{ws}/samples:install` and copies the bundle's
  files create-only into each sample table's managed folder. An accepted install runs as its holder: its tables
  recheck the principal, the organization and the schema, not the token it was sent with. An install a stopped
  server left running ends `failed` at the next start, and so does a running install when a second `platformd`
  starts on the same database: stop the old container before starting the new one. Unset, an install ends `failed`
  with "no files" and can be retried. Commits, refused Iceberg requests and the samples install write no audit
  record yet.
