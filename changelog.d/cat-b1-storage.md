- Added: the storage extension point (`krishiv-platform-ext`): the `StorageBackend` trait, the key modes and the
  one prefix normaliser, the session policies a temporary key is scoped by, the folder backend, an AWS Signature
  Version 4 signer, the `static` and `sts` backends for S3-compatible stores (AWS STS or MinIO's) with the key
  cache, server-side copies as one-part multipart uploads that never replace a target, the `sts` start
  probe, and the backend suite and storage isolation tests on MinIO (`krishiv-platform-ext-tests`).
