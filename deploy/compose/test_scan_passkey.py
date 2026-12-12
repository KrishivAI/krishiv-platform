# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""scan-passkey.py: the registration answer is WebAuthn's JSON form of a `none` attestation for the options given."""

import base64
import hashlib
import importlib.util
import io
import json
import pathlib
import sys
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("scan_passkey", HERE / "scan-passkey.py")
assert spec is not None and spec.loader is not None
scan_passkey = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scan_passkey)

BEGIN = {
    "challenge_id": "ch-1",
    "options": {
        "publicKey": {
            "rp": {"id": "localhost", "name": "Krishiv"},
            "challenge": "q83vEjRWeJA",
            "user": {"id": "dXNlcg", "name": "a@b.c", "displayName": "A"},
        }
    },
}


def unb64(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def decode(data: bytes, at: int = 0) -> tuple[object, int]:
    """The CBOR decoder of the kinds scan-passkey.py writes, to read its output back."""
    major, info = data[at] >> 5, data[at] & 31
    at += 1
    if info < 24:
        n = info
    else:
        size = {24: 1, 25: 2, 26: 4, 27: 8}[info]
        n = int.from_bytes(data[at : at + size], "big")
        at += size
    if major == 0:
        return n, at
    if major == 1:
        return -1 - n, at
    if major == 2:
        return data[at : at + n], at + n
    if major == 3:
        return data[at : at + n].decode(), at + n
    if major == 5:
        out = {}
        for _ in range(n):
            k, at = decode(data, at)
            out[k], at = decode(data, at)
        return out, at
    raise ValueError(major)


class ScanPasskey(unittest.TestCase):
    def test_answer_is_a_none_attestation_for_the_rp_and_challenge(self) -> None:
        body = scan_passkey.answer(BEGIN, "http://localhost:8470")
        self.assertEqual(body["challenge_id"], "ch-1")
        cred = body["credential"]
        self.assertEqual(cred["type"], "public-key")
        self.assertEqual(cred["id"], cred["rawId"])
        client = json.loads(unb64(cred["response"]["clientDataJSON"]))
        self.assertEqual(
            client,
            {
                "type": "webauthn.create",
                "challenge": "q83vEjRWeJA",
                "origin": "http://localhost:8470",
                "crossOrigin": False,
            },
        )
        raw = unb64(cred["response"]["attestationObject"])
        obj, end = decode(raw)
        self.assertEqual(end, len(raw))
        assert isinstance(obj, dict)
        self.assertEqual(obj["fmt"], "none")
        self.assertEqual(obj["attStmt"], {})
        auth = obj["authData"]
        self.assertEqual(auth[:32], hashlib.sha256(b"localhost").digest())
        self.assertEqual(auth[32], 0x45)  # UP, UV, AT
        self.assertEqual(auth[33:37], bytes(4))
        self.assertEqual(auth[37:53], bytes(16))
        n = int.from_bytes(auth[53:55], "big")
        self.assertEqual(auth[55 : 55 + n], unb64(cred["id"]))
        key, end = decode(auth, 55 + n)
        self.assertEqual(end, len(auth))
        self.assertEqual(
            key,
            {1: 2, 3: -7, -1: 1, -2: scan_passkey.P256_X, -3: scan_passkey.P256_Y},
        )

    def test_the_base_point_is_on_p256(self) -> None:
        p = 2**256 - 2**224 + 2**192 + 2**96 - 1
        b = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
        x = int.from_bytes(scan_passkey.P256_X, "big")
        y = int.from_bytes(scan_passkey.P256_Y, "big")
        self.assertEqual((y * y - (x * x * x - 3 * x + b)) % p, 0)

    def test_each_answer_has_its_own_credential_id(self) -> None:
        a = scan_passkey.answer(BEGIN, "http://localhost:8470")
        b = scan_passkey.answer(BEGIN, "http://localhost:8470")
        self.assertNotEqual(a["credential"]["id"], b["credential"]["id"])

    def test_cbor_lengths_past_one_byte(self) -> None:
        self.assertEqual(scan_passkey.cbor(23), b"\x17")
        self.assertEqual(scan_passkey.cbor(24), b"\x18\x18")
        self.assertEqual(scan_passkey.cbor(300), b"\x19\x01\x2c")
        self.assertEqual(scan_passkey.cbor(-7), b"\x26")
        self.assertEqual(decode(scan_passkey.cbor(bytes(70)))[0], bytes(70))

    def test_main_needs_the_origin_and_refuses_a_challenge_that_is_not_base64url(
        self,
    ) -> None:
        with (
            mock.patch.object(sys, "argv", ["scan-passkey.py"]),
            mock.patch.object(sys, "stderr", io.StringIO()),
        ):
            self.assertEqual(scan_passkey.main(), 64)
        bad = json.loads(json.dumps(BEGIN))
        bad["options"]["publicKey"]["challenge"] = "not base64!"
        with (
            mock.patch.object(sys, "argv", ["scan-passkey.py", "http://localhost"]),
            mock.patch.object(sys, "stdin", io.StringIO(json.dumps(bad))),
            self.assertRaises(ValueError),
        ):
            scan_passkey.main()
        out = io.StringIO()
        with (
            mock.patch.object(sys, "argv", ["scan-passkey.py", "http://localhost"]),
            mock.patch.object(sys, "stdin", io.StringIO(json.dumps(BEGIN))),
            mock.patch.object(sys, "stdout", out),
        ):
            self.assertEqual(scan_passkey.main(), 0)
        self.assertEqual(json.loads(out.getvalue())["challenge_id"], "ch-1")


if __name__ == "__main__":
    unittest.main()
