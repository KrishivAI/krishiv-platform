# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The onboarding e2e test's secret search: the run's transcript must
hold none of the secrets the run made.

- The transcripts are JSON-lines files: the scripted agent's (`agent.py --transcript`: every command, its stdout
  and stderr, every hook call and answer) and the MCP client's log (E7). A line that is not JSON is searched as
  text.
- The secrets come from one JSON object, label to value or to a list of values: the setup link's token, the
  password, the passkey's credential id, every token issued (the harness reads those from the database after the
  run). Each of those labels (`REQUIRED`) must be there with at least one value (`issued` is a list of at least one
  token, and no label is an empty list): a check with nothing to search for passes whatever the transcript holds, so
  a harness that read no tokens fails here instead (Opus review of 0a5999d4a, F1; Fable review of 1e3722c91, 1). The
  passkey credential id must decode as base64 (either alphabet): it is searched for by its bytes, so an id that does
  not decode is refused rather than searched for as text alone (Fable, 2). A value under `MIN_LENGTH` characters is refused: it would match by chance, and
  no secret of a run is that short. An empty transcript file is refused for the same reason.
- Each line is searched as written and, when it parses as JSON, in every string inside it (keys too), each as is
  and percent-decoded (`%2F` and `%2f`, `+` for a space), for the value itself, its JSON-escaped form and its
  base64 encodings (standard and URL-safe, with and without padding), the value encoded alone and inside a longer
  encoded text (a Basic auth header, a JWT or a JSON body encoded whole): the value starts at a byte offset of 0, 1
  or 2 modulo 3 there, so for each of the three the characters that come from the value's bytes alone are searched
  (F2). A value that decodes as base64 in one alphabet, standard or URL-safe (a passkey credential id: the server
  stores base64url, the DevTools protocol returns standard base64), is searched for by its bytes too: their base64 in
  both alphabets (padded and not) and hex (lower and upper case), the forms a WebAuthn id is logged in (F3), and those bytes
  inside a longer encoded text (the registration response's `attestationObject` holds the raw id; Opus delta
  2bc4f8e29, G1).
- A hit names the secret's label, the form found, the file and the line, never the value (R1: the report is
  output too).

Standard library only, like `check_page.py`.

Usage:
  secret_check.py SECRETS TRANSCRIPT...

Exit 0 when no secret is found, 1 when any is (one `secret found:` line per hit on stderr), 2 on a usage error
(a missing file, an empty transcript, a secrets file that is not an object of strings, a required label missing, no
issued token, a label with an empty list, a value that is too short, a passkey credential id that does not decode).
"""

from __future__ import annotations

import base64
import binascii
import json
import re
import sys
import urllib.parse
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

MIN_LENGTH = 8
# The secrets every run makes; `issued` is a list of at least one token.
REQUIRED = ("setup token", "password", "passkey credential id", "issued")
CREDENTIAL = "passkey credential id"
URLSAFE = str.maketrans("+/", "-_")
# One alphabet per value: standard (`+/`) or URL-safe (`-_`), never both.
BASE64_ALPHABETS = (re.compile(r"^[A-Za-z0-9+/]+={0,2}$"), re.compile(r"^[A-Za-z0-9_-]+={0,2}$"))


class SecretsError(ValueError):
    """The secrets file cannot be used."""


@dataclass(frozen=True)
class Hit:
    """One secret found: where and in which form; never the value."""

    label: str
    form: str
    file: str
    line: int

    def __str__(self) -> str:
        return f"secret found: {self.label} ({self.form}) at {self.file}:{self.line}"


def load_secrets(data: Any) -> list[tuple[str, str]]:
    """The (label, value) pairs of a parsed secrets object; a list value gives one pair per item."""
    if not isinstance(data, dict):
        raise SecretsError("the secrets file is one JSON object, label to value or to a list of values")
    missing = [label for label in REQUIRED if label not in data]
    if missing:
        raise SecretsError(f"the secrets file has no {', '.join(missing)}: every run makes these")
    if not isinstance(data["issued"], list) or not data["issued"]:
        raise SecretsError("issued: a list of at least one token (the harness read none)")
    pairs: list[tuple[str, str]] = []
    for label, value in data.items():
        if isinstance(value, list) and not value:
            raise SecretsError(f"{label}: an empty list searches nothing (the harness read none)")
        values = value if isinstance(value, list) else [value]
        for index, item in enumerate(values):
            name = f"{label}[{index}]" if isinstance(value, list) else label
            if not isinstance(item, str):
                raise SecretsError(f"{name}: a secret is a string")
            if len(item) < MIN_LENGTH:
                raise SecretsError(f"{name}: shorter than {MIN_LENGTH} characters")
            if label == CREDENTIAL and decoded_id(item) is None:
                raise SecretsError(f"{name}: does not decode as base64 or base64url")
            pairs.append((name, item))
    return pairs


def base64_cores(raw: bytes) -> list[str]:
    """The standard base64 characters that come from `raw`'s bytes alone, for each of its three alignments inside a
    longer encoded text: `raw` after k bytes (k = 0, 1, 2) encodes to these characters whatever comes before or after.
    """
    cores: list[str] = []
    for k in range(3):
        encoded = base64.b64encode(b"\0" * k + raw).decode("ascii").rstrip("=")
        # The first ceil(4k/3) characters hold bits of the k bytes before; the last one, when the length is not a
        # multiple of 3, holds bits of the byte after.
        start = -(-4 * k // 3)
        end = len(encoded) - (1 if (k + len(raw)) % 3 else 0)
        cores.append(encoded[start:end])
    return cores


def decoded_id(value: str) -> bytes | None:
    """The bytes of a value that decodes as base64 in one alphabet, standard or URL-safe (padded or not), else None."""
    if not any(alphabet.match(value) for alphabet in BASE64_ALPHABETS):
        return None
    bare = value.rstrip("=")
    if len(bare) % 4 == 1:
        return None
    try:
        return base64.urlsafe_b64decode(bare.translate(URLSAFE) + "=" * (-len(bare) % 4))
    except (binascii.Error, ValueError):
        return None


def forms(value: str) -> list[tuple[str, str]]:
    """The forms of a value searched for, each with its name; duplicates dropped."""
    raw = value.encode("utf-8")
    found: list[tuple[str, str]] = [
        ("as is", value),
        ("JSON-escaped", json.dumps(value)[1:-1]),
        ("base64", base64.b64encode(raw).decode("ascii")),
        ("base64", base64.b64encode(raw).decode("ascii").rstrip("=")),
        ("base64url", base64.urlsafe_b64encode(raw).decode("ascii")),
        ("base64url", base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")),
    ]
    for core in base64_cores(raw):
        found.append(("base64 inside a longer text", core))
        found.append(("base64url inside a longer text", core.translate(URLSAFE)))
    decoded = decoded_id(value)
    if decoded:
        found.extend(
            [
                ("decoded id as base64", base64.b64encode(decoded).decode("ascii")),
                ("decoded id as base64", base64.b64encode(decoded).decode("ascii").rstrip("=")),
                ("decoded id as base64url", base64.urlsafe_b64encode(decoded).decode("ascii")),
                ("decoded id as base64url", base64.urlsafe_b64encode(decoded).decode("ascii").rstrip("=")),
                ("decoded id as hex", decoded.hex()),
                ("decoded id as hex", decoded.hex().upper()),
            ]
        )
        for core in base64_cores(decoded):
            found.append(("decoded id inside a longer text", core))
            found.append(("decoded id inside a longer text", core.translate(URLSAFE)))
    seen: set[str] = set()
    unique: list[tuple[str, str]] = []
    for name, text in found:
        if text not in seen:
            seen.add(text)
            unique.append((name, text))
    return unique


def strings(node: Any) -> Iterator[str]:
    """Every string in a parsed JSON value, object keys included."""
    if isinstance(node, str):
        yield node
    elif isinstance(node, dict):
        for key, item in node.items():
            yield key
            yield from strings(item)
    elif isinstance(node, list):
        for item in node:
            yield from strings(item)


def texts(line: str) -> list[str]:
    """The texts of one transcript line that are searched: the line, its JSON strings, each percent-decoded."""
    found = [line]
    try:
        found.extend(strings(json.loads(line)))
    except ValueError:
        pass
    decoded: list[str] = []
    for text in found:
        decoded.append(text)
        if "%" in text or "+" in text:
            decoded.append(urllib.parse.unquote(text))
            decoded.append(urllib.parse.unquote_plus(text))
    return decoded


def search(secrets: list[tuple[str, str]], name: str, content: str) -> list[Hit]:
    """The hits in one transcript file's content, at most one per secret and line."""
    hits: list[Hit] = []
    searched = [(label, forms(value)) for label, value in secrets]
    for number, line in enumerate(content.splitlines(), start=1):
        candidates = texts(line)
        for label, variants in searched:
            for form, text in variants:
                if any(text in candidate for candidate in candidates):
                    hits.append(Hit(label, form, name, number))
                    break
    return hits


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print("usage: secret_check.py SECRETS TRANSCRIPT...", file=sys.stderr)
        return 2
    try:
        secrets = load_secrets(json.loads(Path(argv[0]).read_text(encoding="utf-8")))
        contents = [(path, Path(path).read_text(encoding="utf-8", errors="replace")) for path in argv[1:]]
        empty = [path for path, content in contents if not content.strip()]
        if empty:
            raise SecretsError(f"an empty transcript searches nothing: {', '.join(empty)}")
    except (OSError, ValueError) as error:
        print(f"secret_check: {error}", file=sys.stderr)
        return 2
    hits = [hit for path, content in contents for hit in search(secrets, path, content)]
    for hit in hits:
        print(hit, file=sys.stderr)
    if hits:
        return 1
    print(f"no secret found ({len(secrets)} secrets, {len(contents)} transcripts)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
