- Internal: `StorageBackend` reads one whole object within a byte bound and writes one new object under a `commit`
  key (create-only, 10 s), in `krishiv-platform-ext`; nothing calls either yet.
