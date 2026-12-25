- Added: a Kubernetes trust rule takes the cluster's public keys as a JWK set (`keys`, at most 16 KiB and 10 RS256 or
  ES256 keys, no private member) for a cluster whose discovery the platform cannot reach; the keys verify that rule's
  tokens only and are never shown back. A rule as listed tells whether it carries them (`keys_pasted`).
