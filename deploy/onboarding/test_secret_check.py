# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""Tests of `secret_check.py`, the e2e test's secret search (E4).

Run: `python3 -m unittest discover -s deploy/onboarding` (standard library only).
"""

from __future__ import annotations

import base64
import contextlib
import io
import json
import tempfile
import unittest
import urllib.parse
from pathlib import Path

import secret_check

TOKEN = "st_9f8e7d6c5b4a/+="
PASSWORD = 'pa"ss wörd\\42'
# A WebAuthn credential id as the server stores it: base64url, no padding; its bytes hold `+` and `/` in standard base64.
CREDENTIAL_BYTES = bytes(range(250, 256)) + b"\x00\x10\x83\xfe\xff\x3e\x3f\x7b"
CREDENTIAL = base64.urlsafe_b64encode(CREDENTIAL_BYTES).decode().rstrip("=")
SECRETS = {
    "setup token": TOKEN,
    "password": PASSWORD,
    "passkey credential id": CREDENTIAL,
    "issued": ["tok_aaaaaaaaaaaa", "tok_bbbbbbbbbbbb"],
}


def command(stdout: str) -> str:
    return json.dumps({"kind": "command", "step": 4, "command": "krishiv setup --open", "stdout": stdout})


def found(content: str, secrets: dict[str, object] | None = None) -> list[secret_check.Hit]:
    return secret_check.search(secret_check.load_secrets(secrets or SECRETS), "t.jsonl", content)


class LoadSecrets(unittest.TestCase):
    def test_lists_give_one_label_per_item(self) -> None:
        pairs = secret_check.load_secrets(SECRETS)
        self.assertEqual(
            [label for label, _ in pairs],
            ["setup token", "password", "passkey credential id", "issued[0]", "issued[1]"],
        )

    def test_refusals(self) -> None:
        for extra in ({"a": 12345678}, {"a": "short"}, {"a": ["long enough", "short"]}):
            with self.subTest(extra=extra), self.assertRaises(secret_check.SecretsError):
                secret_check.load_secrets({**SECRETS, **extra})
        with self.assertRaises(secret_check.SecretsError):
            secret_check.load_secrets([TOKEN])

    def test_every_required_label(self) -> None:
        # F1: a harness that read nothing must not pass vacuously.
        for label in secret_check.REQUIRED:
            data = {key: value for key, value in SECRETS.items() if key != label}
            with self.subTest(label=label), self.assertRaisesRegex(secret_check.SecretsError, label):
                secret_check.load_secrets(data)
        with self.assertRaises(secret_check.SecretsError):
            secret_check.load_secrets({})

    def test_every_required_label_gives_a_value(self) -> None:
        # Fable review of 1e3722c91, 1: an empty list under any label searches nothing.
        for label in secret_check.REQUIRED:
            with self.subTest(label=label), self.assertRaisesRegex(secret_check.SecretsError, label):
                secret_check.load_secrets({**SECRETS, label: []})

    def test_credential_id_that_does_not_decode_is_refused(self) -> None:
        # Fable review of 1e3722c91, 2: searched for by its bytes, so it must decode.
        for value in ("not an id at all", "abcdefghi", "ab+cd_efgh"):
            with self.subTest(value=value), self.assertRaisesRegex(secret_check.SecretsError, "passkey credential id"):
                secret_check.load_secrets({**SECRETS, "passkey credential id": value})

    def test_no_issued_token_is_refused(self) -> None:
        for issued in ([], "tok_aaaaaaaaaaaa"):
            with self.subTest(issued=issued), self.assertRaisesRegex(secret_check.SecretsError, "issued"):
                secret_check.load_secrets({**SECRETS, "issued": issued})


class Search(unittest.TestCase):
    def test_clean_transcript(self) -> None:
        self.assertEqual(found(command("opened setup page") + "\n" + command('{"setup":"pending"}')), [])

    def test_value_in_stdout(self) -> None:
        hits = found(command("ok\n") + "\n" + command(f"http://localhost:8470/setup#{TOKEN}"))
        self.assertEqual(hits, [secret_check.Hit("setup token", "as is", "t.jsonl", 2)])

    def test_json_escaped_value_in_raw_line(self) -> None:
        # The line holds `pa\"ss wörd\\42`: found through the parsed strings.
        hits = found(command(f"password: {PASSWORD}"))
        self.assertEqual([(hit.label, hit.line) for hit in hits], [("password", 1)])

    def test_value_in_a_key_and_nested(self) -> None:
        line = json.dumps({"kind": "mcp", "answer": {"result": {TOKEN: [1]}}})
        self.assertEqual([hit.label for hit in found(line)], ["setup token"])
        line = json.dumps({"kind": "mcp", "arguments": {"sql": ["x", {"y": "tok_bbbbbbbbbbbb"}]}})
        self.assertEqual([hit.label for hit in found(line)], ["issued[1]"])

    def test_percent_encoded_any_case_and_plus(self) -> None:
        upper = urllib.parse.quote(TOKEN, safe="")
        # TOKEN is lower case apart from its escaped characters, so `lower()` changes only the hex digits.
        for text in (upper, upper.lower(), urllib.parse.quote_plus(PASSWORD)):
            with self.subTest(text=text):
                self.assertEqual(len(found(command(f"GET /setup?t={text}"))), 1)

    def test_base64_forms(self) -> None:
        raw = TOKEN.encode()
        for text in (
            base64.b64encode(raw).decode(),
            base64.urlsafe_b64encode(raw).decode().rstrip("="),
        ):
            with self.subTest(text=text):
                hits = found(command(f"Authorization: Basic {text}"))
                self.assertEqual([hit.label for hit in hits], ["setup token"])
                self.assertTrue(hits[0].form.startswith("base64"))

    def test_base64_inside_a_longer_text(self) -> None:
        # F2: a Basic auth header, a JWT payload or a JSON body encoded whole; the secret at byte offsets 0, 1 and 2
        # modulo 3, with text after it of each length too.
        for before in ("", "a", "ab", "admin@x.io:", "xadmin@x.io:"):
            for after in ("", "1", "12", '"}'):
                raw = (before + PASSWORD + after).encode()
                for text in (
                    base64.b64encode(raw).decode(),
                    base64.urlsafe_b64encode(raw).decode().rstrip("="),
                ):
                    with self.subTest(before=before, after=after, text=text):
                        hits = found(command(f"Authorization: Basic {text}"))
                        self.assertEqual([hit.label for hit in hits], ["password"])

    def test_base64_cores_are_alignment_exact(self) -> None:
        raw = PASSWORD.encode()
        for k, core in enumerate(secret_check.base64_cores(raw)):
            for prefix in (b"\x00" * k, b"\xff" * k):
                for suffix in (b"", b"\x00", b"\xff\xff"):
                    with self.subTest(k=k, prefix=prefix, suffix=suffix):
                        self.assertIn(core, base64.b64encode(prefix + raw + suffix).decode())

    def test_credential_id_bytes_in_other_forms(self) -> None:
        # F3: the id's bytes in standard base64 (padded or not) and hex in either case.
        standard = base64.b64encode(CREDENTIAL_BYTES).decode()
        self.assertTrue("+" in standard or "/" in standard)
        for text in (standard, standard.rstrip("="), CREDENTIAL_BYTES.hex(), CREDENTIAL_BYTES.hex().upper()):
            with self.subTest(text=text):
                hits = found(command(f"credential {text} registered"))
                self.assertEqual([hit.label for hit in hits], ["passkey credential id"])
                self.assertTrue(hits[0].form.startswith("decoded id"))

    def test_credential_id_bytes_inside_a_longer_text(self) -> None:
        # G1: the attestation object carries the raw id inside its CBOR, logged base64url as one text.
        for before in (b"", b"x", b"xx", b"\xa3cfmt"):
            raw = before + CREDENTIAL_BYTES + b"yy"
            for text in (base64.b64encode(raw).decode(), base64.urlsafe_b64encode(raw).decode().rstrip("=")):
                with self.subTest(before=before, text=text):
                    hits = found(json.dumps({"kind": "person", "attestationObject": text}))
                    self.assertEqual([hit.label for hit in hits], ["passkey credential id"])

    def test_credential_id_in_either_alphabet_found_in_the_other(self) -> None:
        # Fable review of 1e3722c91, 2: the DevTools protocol gives standard base64; the id holds `+` and `/` there.
        raw = bytes.fromhex("fbefbefffe108310518720928b30d38f")  # standard base64: ++++//4Q...
        standard = base64.b64encode(raw).decode()
        url = base64.urlsafe_b64encode(raw).decode().rstrip("=")
        self.assertTrue("+" in standard and "/" in standard)
        for given, logged in ((standard, url), (standard, raw.hex()), (url, standard), (standard, url + "==")):
            with self.subTest(given=given, logged=logged):
                hits = found(command(f"credential {logged} registered"), {**SECRETS, "passkey credential id": given})
                self.assertEqual([hit.label for hit in hits], ["passkey credential id"])

    def test_decoded_id(self) -> None:
        self.assertEqual(secret_check.decoded_id(CREDENTIAL), CREDENTIAL_BYTES)
        self.assertEqual(secret_check.decoded_id(CREDENTIAL + "=" * (-len(CREDENTIAL) % 4)), CREDENTIAL_BYTES)
        standard = base64.b64encode(CREDENTIAL_BYTES).decode()
        self.assertEqual(secret_check.decoded_id(standard), CREDENTIAL_BYTES)
        self.assertEqual(secret_check.decoded_id(standard.rstrip("=")), CREDENTIAL_BYTES)
        for value in (TOKEN, PASSWORD, "abcde", "ab+cd_efgh"):
            with self.subTest(value=value):
                self.assertIsNone(secret_check.decoded_id(value))

    def test_plain_text_line(self) -> None:
        self.assertEqual(len(found(f"not json {PASSWORD} here")), 1)

    def test_one_hit_per_secret_and_line(self) -> None:
        hits = found(command(f"{TOKEN} {TOKEN} tok_aaaaaaaaaaaa"))
        self.assertEqual([hit.label for hit in hits], ["setup token", "issued[0]"])

    def test_hit_never_prints_the_value(self) -> None:
        text = str(secret_check.Hit("password", "as is", "t.jsonl", 3))
        self.assertEqual(text, "secret found: password (as is) at t.jsonl:3")
        self.assertNotIn(PASSWORD, text)


class Main(unittest.TestCase):
    def run_main(self, args: list[str]) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = secret_check.main(args)
        return code, out.getvalue(), err.getvalue()

    def test_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder)
            secrets = base / "secrets.json"
            secrets.write_text(json.dumps(SECRETS), encoding="utf-8")
            clean, dirty = base / "clean.jsonl", base / "dirty.jsonl"
            clean.write_text(command("opened setup page") + "\n", encoding="utf-8")
            dirty.write_text(command(f"token {TOKEN}") + "\n", encoding="utf-8")

            code, out, _ = self.run_main([str(secrets), str(clean)])
            self.assertEqual((code, out), (0, "no secret found (5 secrets, 1 transcripts)\n"))

            code, _, err = self.run_main([str(secrets), str(clean), str(dirty)])
            self.assertEqual(code, 1)
            self.assertEqual(err, f"secret found: setup token (as is) at {dirty}:1\n")
            self.assertNotIn(TOKEN, err)

            self.assertEqual(self.run_main([str(secrets)])[0], 2)
            self.assertEqual(self.run_main([str(secrets), str(base / "missing")])[0], 2)
            short = base / "short.json"
            short.write_text(json.dumps({**SECRETS, "a": "x"}), encoding="utf-8")
            code, _, err = self.run_main([str(short), str(clean)])
            self.assertEqual((code, err), (2, "secret_check: a: shorter than 8 characters\n"))

            # F1: nothing to search for, or nothing to search in, is a usage error, not a pass.
            nothing = base / "nothing.json"
            nothing.write_text("{}", encoding="utf-8")
            self.assertEqual(self.run_main([str(nothing), str(clean)])[0], 2)
            empty = base / "empty.jsonl"
            for content in ("", "\n \n"):
                empty.write_text(content, encoding="utf-8")
                code, out, err = self.run_main([str(secrets), str(clean), str(empty)])
                self.assertEqual((code, out), (2, ""))
                self.assertIn("empty transcript", err)


if __name__ == "__main__":
    unittest.main()
