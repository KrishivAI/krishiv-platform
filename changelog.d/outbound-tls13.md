- Changed: the platform's outbound HTTPS client uses TLS 1.3 only. Connections to OIDC identity providers and
  S3-compatible object stores still accept TLS 1.2, since a customer's own may have nothing newer.
