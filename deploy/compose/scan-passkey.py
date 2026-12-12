# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The release scan's passkey (scan-token.sh): answers a registration's options with a `none` attestation.

Reads `POST /api/v1/me/credentials/passkey:begin`'s answer on stdin and prints `:finish`'s body on stdout, with
`origin` (the console's) as argv[1]. The first person a setup link makes holds a restricted session until a second
step is enrolled; this is that step for a scan's own, throwaway install. Nothing
ever signs with this passkey: its public key is the P-256 base point, a valid point whose private key is 1, so it
must never be registered anywhere but a scan's install, which the scan deletes. Standard library only.
"""

import base64
import hashlib
import json
import os
import re
import sys

# The P-256 base point (SEC 2, section 2.4.2).
P256_X = bytes.fromhex(
    "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"
)
P256_Y = bytes.fromhex(
    "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
)
# User present, user verified (the server requires it), attested credential data included.
FLAGS = 0x01 | 0x04 | 0x40


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def unb64url(text: str) -> bytes:
    if not re.fullmatch(r"[A-Za-z0-9_-]*", text):
        raise ValueError("not base64url")
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def cbor_head(major: int, n: int) -> bytes:
    if n < 24:
        return bytes([major << 5 | n])
    for info, size in ((24, 1), (25, 2), (26, 4), (27, 8)):
        if n < 1 << (8 * size):
            return bytes([major << 5 | info]) + n.to_bytes(size, "big")
    raise ValueError(n)


def cbor(value: object) -> bytes:
    """CBOR (RFC 8949) of the few kinds WebAuthn's attestation object uses: int, bytes, str, dict."""
    if isinstance(value, bool):
        raise TypeError("bool")
    if isinstance(value, int):
        return cbor_head(0, value) if value >= 0 else cbor_head(1, -1 - value)
    if isinstance(value, bytes):
        return cbor_head(2, len(value)) + value
    if isinstance(value, str):
        data = value.encode()
        return cbor_head(3, len(data)) + data
    if isinstance(value, dict):
        return cbor_head(5, len(value)) + b"".join(
            cbor(k) + cbor(v) for k, v in value.items()
        )
    raise TypeError(type(value).__name__)


def answer(begin: dict, origin: str) -> dict:
    options = begin["options"]["publicKey"]
    rp_id = options["rp"]["id"]
    client_data = json.dumps(
        {
            "type": "webauthn.create",
            "challenge": options["challenge"],
            "origin": origin,
            "crossOrigin": False,
        },
        separators=(",", ":"),
    ).encode()
    credential_id = os.urandom(16)
    # COSE_Key (RFC 9053): kty EC2, alg ES256, crv P-256, x, y.
    cose_key = cbor({1: 2, 3: -7, -1: 1, -2: P256_X, -3: P256_Y})
    auth_data = (
        hashlib.sha256(rp_id.encode()).digest()
        + bytes([FLAGS])
        + (0).to_bytes(4, "big")
        + bytes(16)  # AAGUID: none
        + len(credential_id).to_bytes(2, "big")
        + credential_id
        + cose_key
    )
    attestation = cbor({"fmt": "none", "attStmt": {}, "authData": auth_data})
    return {
        "challenge_id": begin["challenge_id"],
        "name": "release scan",
        "credential": {
            "id": b64url(credential_id),
            "rawId": b64url(credential_id),
            "type": "public-key",
            "response": {
                "attestationObject": b64url(attestation),
                "clientDataJSON": b64url(client_data),
            },
            "extensions": {},
        },
    }


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: scan-passkey.py ORIGIN < begin.json", file=sys.stderr)
        return 64
    begin = json.load(sys.stdin)
    # The challenge must be base64url (WebAuthn's JSON form); refuse anything else before answering it.
    unb64url(begin["options"]["publicKey"]["challenge"])
    json.dump(answer(begin, sys.argv[1]), sys.stdout)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
