- Added: the compute-internal listener checks a member's token for real. `platformd serve` verifies it against the
  `platform` issuer's published keys (ES256, a `kid` it knows, issuer `platform`, not expired, 60 seconds of clock
  skew), reloads those keys at least every 5 minutes and once a new key is published, and refuses every token
  while no key is published (before `init`).
