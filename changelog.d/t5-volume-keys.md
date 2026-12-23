- Added: `KRISHIV_OBJECT_STORE_KEY_MODE=sts`: the URLs of volume uploads and downloads are signed with short-lived keys,
  each cut by the object store's STS for one file, instead of the install's one key. `KRISHIV_OBJECT_STORE_STS_URL`,
  `KRISHIV_OBJECT_STORE_STS_ROLE_ARN` and `KRISHIV_OBJECT_STORE_STS_DIALECT` (`aws` or `minio`) say where and how;
  `aws` needs the URL and the role. Until the STS has cut a first key, uploads and downloads answer
  `503 KRISHIV_STORAGE_KEYS_NOT_READY`. The default stays `static`;
  `compose.yml` sets `sts`, with its own object store's STS. New keys are limited per person (600 a minute), organization and server;
  past a limit the answer is `429` with `Retry-After`. Every key is recorded in the new table `vended_keys` before it is used; the records are kept
  for one year, longer under a legal hold. A URL can end earlier than with `static`: when its key does.
