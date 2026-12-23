- Added: Iceberg clients can get a storage key for one managed table in S3 or MinIO, on a table load with
  `X-Iceberg-Access-Delegation: vended-credentials` or from `GET …/tables/{table}/credentials`. A key reads the table's
  files, and writes them for a caller with `WRITE` on the table (`credentials` needs `X-Krishiv-Access: write` for that),
  for at most 15 minutes. It needs `KRISHIV_OBJECT_STORE_KEY_MODE=sts`.
- Changed: a managed table with a row policy cannot be loaded through the Iceberg catalog, by anyone. The answer is
  `403 KRISHIV_TABLE_HAS_ROW_POLICY`, because the table's files hold every row.
