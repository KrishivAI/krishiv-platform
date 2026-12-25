- Added: managed tables in S3 or MinIO. `KRISHIV_STORAGE_ROOT` takes `s3://<bucket>/<prefix>/` in the bucket of
  `KRISHIV_OBJECT_STORE_BUCKET`, and with key mode `sts` each commit writes under a key cut for its one table. A folder
  root works as before. Computes that `platformd` starts do not see tables on such a root yet, and uploaded files are
  not loaded into them.
