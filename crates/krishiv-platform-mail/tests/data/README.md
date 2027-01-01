<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
# Test TLS material for `tests/send.rs`, the same as the outbound crate's

- `ca.der`: a self-signed test CA (P-256, valid to 2126). Its private key was discarded when it was made, so no other
  certificate can be issued under it.
- `server.der`: a certificate for `idp.test` (a reserved name, RFC 6761) issued by that CA.
- `server.key.der`: that certificate's PKCS#8 private key. It protects nothing: the test server on 127.0.0.1 uses it,
  and only a client that trusts `ca.der` (the tests' own) accepts the certificate.

Made with `openssl req -x509 -newkey ec ...` (CA), `openssl x509 -req ... -extfile` (SAN `DNS:idp.test`,
`extendedKeyUsage=serverAuth`), then `openssl x509|pkcs8 -outform DER`.
