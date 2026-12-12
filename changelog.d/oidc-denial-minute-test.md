- Internal: the OIDC callback test fixes the denial minute, so its cap of 10 records no longer splits over two
  minutes on a loaded machine (a flaky failure seen 2026-12-06).
