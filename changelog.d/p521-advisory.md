- Security: `p521` 0.14.1 and `ecdsa` 0.17.1 (RUSTSEC-2026-0662). The platform uses P-521 only to verify passkey
  signatures (through webauthn-rs) and never signs with it, so no key needs rotating.
