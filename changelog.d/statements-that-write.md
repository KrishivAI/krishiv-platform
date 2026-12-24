- Added: a workspace operator's or admin's statement may write the tables its grants allow (`INSERT`), on a compute whose
  engine takes writes (0.4.0). It names every table: a file path, client code, `SET` and temporary views are refused
  with `KRISHIV_STATEMENT_NOT_ALLOWED`. Everybody else's statements, agents' included, only read, as before.
- Added: a statement that may write is sent to the compute once. A repeat with the same `Idempotency-Key` follows it and never
  sends it again, also when the first answer was lost.
- Upgrade: restart a compute that was started before the upgrade; until then its statements only read.
- Changed: a statement that only reads calls the catalog with the scope `read`, so code in it cannot change the catalog,
  whatever its owner may do.
