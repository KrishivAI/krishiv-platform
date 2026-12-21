- Internal: identity signs a statement assertion (`at+jwt`, ES256, 24 hours, audience `krishiv:member:<id>`, scope
  `statement:<id>`) and a 15-minute statement token, and verifies the assertion against the compute-internal
  listener's own issuer; the HTTP caller has a `statement` token kind that names its statement and principal. A
  rotated-out signing key now stays served for 25 hours, so an assertion signed just before a key change still
  verifies (C-6).
