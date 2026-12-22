# krishiv-platform-secrets

Layer 3 module crate (TA3.6's `secrets`, O16): the secrets' store. **Our own encryption code**: every change gets a
Fable review (P7's risk row), and nothing here prints, logs or serializes a key or a value.

Design: the secrets' store design note in the maintainers' notes.

Rules: AES-256-GCM (`aes-gcm`) is the one primitive; nonces from `getrandom`, never a counter; decryption is in
place into `Zeroizing` buffers; `Key32` and `SecretValue` have no `Debug` that shows bytes. No crate edge to
`krishiv-platform-catalog` (TA3.6 rule 1): the `secrets` table is read in SQL. A new `Purpose` gets its line in
`platformd`'s list of seal callers in the same PR, once that list exists (CR1-T adds it with the first caller).

**State: shapes (CR1-S).** Types only; the envelope, file root, organization keys, read and write paths, `seal`/`open`
and the rewrap come with CR1-T.

## Layout
- `src/lib.rs`: the crate doc and re-exports.
- `src/value.rs`: `SecretValue`, `MAX_VALUE_LEN` (64 KiB).
- `src/seal.rs`: `Sealed` (the on-disk layout, checked before any key is loaded), `Purpose` (`identity.totp`,
  `webhook.signing`), the nonce, tag and wrapped-key lengths.
- `src/webhook.rs`: `generate_signing_secret` (`whsec_` and 43 base64url characters).
- `src/error.rs`: `SecretError`, `Level`.
