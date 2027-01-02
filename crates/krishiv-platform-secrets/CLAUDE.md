# krishiv-platform-secrets

Layer 3 module crate (TA3.6's `secrets`, O16): the secrets' store. **Our own encryption code**: every change gets a
Fable review (P7's risk row), and nothing here prints, logs or serializes a key or a value.

Design: the secrets' store design note in the maintainers' notes.

Rules: AES-256-GCM (`aes-gcm`) is the one primitive; nonces from `getrandom`, never a counter; decryption is in
place into `Zeroizing` buffers; `Key32` and `SecretValue` have no `Debug` that shows bytes. No crate edge to
`krishiv-platform-catalog` (TA3.6 rule 1): the `secrets` table is read in SQL. A new `Purpose` gets its line in
`platformd`'s list of seal callers in the same PR; the first caller adds that list and its test.

Calls to the root key never run while a database connection is held. A write that finds its organization key replaced
returns `false` or `None`, and the caller starts again. Lock order: `org_keys`, then `secret_versions`.
`Secrets::seal` runs before the caller opens a transaction (it takes a connection of its own).

**State:** `platformd` builds the `Secrets` from its root key files (`crates/platformd/src/root_key.rs`), checks them at
the start and runs the rotations every hour. The catalog's secrets routes write through
`crates/platformd/src/secret_vault.rs`; no route reads a value.

## Layout
- `src/lib.rs`: the crate doc and re-exports.
- `src/value.rs`: `SecretValue`, `MAX_VALUE_LEN` (64 KiB).
- `src/seal.rs`: `Sealed` (the on-disk layout, checked before any key is loaded), `Purpose` (`identity.totp`,
  `webhook.signing`), the nonce, tag and wrapped-key lengths.
- `src/envelope.rs`: AES-256-GCM encrypt and decrypt, data keys and their wrapping, the NIST known answers.
- `src/aad.rs`: what each ciphertext is bound to (one fixed encoding).
- `src/keys.rs`: `Secrets`, `ActiveKey`: an organization's keys, their cache, the wrap count, rotation, retirement.
- `src/store.rs`: `insert_secret`, `rotate_secret`, `Secrets::resolve`.
- `src/sealing.rs`: `Secrets::seal` and `open`.
- `src/rewrap.rs`: moving data keys and organization keys after a rotation.
- `src/housekeeping.rs`: `Rotations`, one pass of everything that is due; the caller decides when. Tests in
  `tests/housekeeping.rs`.
- `src/checks.rs`: the start check of the roots (`root_key_checks`).
- `src/file_root.rs`: the root key in a file: format, mode and owner checks.
- `src/webhook.rs`: `generate_signing_secret` (`whsec_` and 43 base64url characters).
- `src/error.rs`: `SecretError`, `Level`.
- `tests/`: `store.rs` (reads and writes), `rotation.rs` (races with rotations), `planted.rs` (moved and edited rows
  and bytes); `common/` holds the root key double.
