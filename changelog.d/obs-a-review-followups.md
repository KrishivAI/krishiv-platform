- Fixed: logged error causes hold only the length of a text the platform did not make (an unknown query or workspace
  id in a path, an OIDC provider's or a storage message), never the text.
- Fixed: `krishiv_platform_http_requests_total` counts requests to the Iceberg REST catalog under their route's
  template, no longer as `unmatched`.
