- Added: `POST /api/v1/w/{ws}/volumes/{vol}:credentials` gives a storage key that reaches one folder or one file of a volume,
  to `read`, `write_files` or `delete_files`, for at most 15 minutes. It needs `KRISHIV_OBJECT_STORE_KEY_MODE=sts`; without it the
  answer is `409 KRISHIV_STORAGE_KEYS_UNAVAILABLE`. A key that is refused answers `403 KRISHIV_STORAGE_KEY_REFUSED`
  and leaves an audit record. Taking a right away stops new keys; one that is already out works until it expires.
- Changed: on MinIO, a path with `*`, `?` or `${` in it gets no key and no download URL (`409 KRISHIV_FILE_URL_UNAVAILABLE`): MinIO
  reads them as a pattern, so a key for it would reach other paths.
