<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
# Test TLS material

- `ca.pem`: a self-signed test CA (P-256, valid to 2126). Its private key is not kept in any repository.
- `server-sha{1,256,384,512}.der`: certificates for `db.test` (a reserved name, RFC 6761) from that CA. They differ in
  the hash of the CA's signature, which is the hash channel binding uses.
- `server.key.der`: the PKCS#8 private key of those four. It protects nothing: only the test servers on 127.0.0.1 use
  it, and only a client that trusts `ca.pem` accepts the certificates.
- `other-ca.pem`: a CA that signed none of them. `ed25519.der`: a certificate whose signature names no hash.
- `rsa-sha256.der`: a self-signed RSA certificate; its private key was not kept.

Made with `openssl req -x509 -newkey ec ...` (the CAs), `openssl x509 -req -sha<n> -extfile ...` (SAN `DNS:db.test`,
`extendedKeyUsage=serverAuth`) and `openssl pkcs8 -topk8 -nocrypt -outform DER`.
