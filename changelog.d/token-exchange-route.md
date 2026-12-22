- Added: a CI job or Kubernetes workload signs in as a service principal by trading its own signed token at
  `POST /api/v1/auth/token` (`grant_type` `urn:ietf:params:oauth:grant-type:token-exchange`, RFC 8693). A matching
  trust rule gives a short `kxat_` token with the rule's scope or a narrower one; every refusal is one
  `KRISHIV_INVALID_SUBJECT_TOKEN` answer, a wider scope `KRISHIV_INVALID_SCOPE`, and exchanges are recorded as
  `token.exchange`.
