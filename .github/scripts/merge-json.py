#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Three-way merge of a JSON file by key, as a git merge driver.

Two branches that each add a key at the same place conflict as text, although nothing disagrees. Here a key only one
side changed takes that side, and an object both changed is merged key by key. Values keep the text they had, so the
diff of a merge shows only what the other side changed. When both sides changed one value differently, the file is
merged as text, with conflict markers as usual.

Usage: merge-json.py BASE OURS THEIRS   (git's %O %A %B; the result is written to OURS; exit 1 on a conflict)
"""

import json
import re
import subprocess
import sys

SPACE = re.compile(r"[ \t\r\n]*")
DECODER = json.JSONDecoder()
MISSING = None


class Conflict(Exception):
    """Both sides changed the same value, or a file is not an object with unique keys."""


class Value:
    """A JSON value: its text, what it means and, for an object, its members in order."""

    def __init__(self, text, start):
        self.members = None
        if text[start] == "{":
            self.members, end = members(text, start)
            self.data = {key: member.data for key, member in self.members.items()}
        else:
            self.data, end = DECODER.raw_decode(text, start)
        self.text = text[start:end]
        self.end = end


def skip(text, at):
    return SPACE.match(text, at).end()


def members(text, start):
    found = {}
    at = skip(text, start + 1)
    if text[at] == "}":
        return found, at + 1
    while True:
        key, at = DECODER.raw_decode(text, at)
        at = skip(text, at)
        if not isinstance(key, str) or text[at] != ":":
            raise ValueError("not a JSON object")
        if key in found:
            raise Conflict(f"the key {key!r} is there twice")
        found[key] = Value(text, skip(text, at + 1))
        at = skip(text, found[key].end)
        if text[at] == "}":
            return found, at + 1
        if text[at] != ",":
            raise ValueError("not a JSON object")
        at = skip(text, at + 1)


def same(left, right):
    if left is MISSING or right is MISSING:
        return left is right
    # As text, not as Python values: there 1, 1.0 and True are equal.
    return json.dumps(left.data) == json.dumps(right.data)


def merge(base, ours, theirs, depth, path):
    """The merged value's text, or MISSING when it was removed."""
    if same(ours, theirs) or same(base, theirs):
        return ours and ours.text
    if same(base, ours):
        return theirs and theirs.text
    if not ours or not theirs or ours.members is None or theirs.members is None:
        raise Conflict(f"both sides changed {path or 'the file'}")
    before = base.members if base and base.members is not None else {}
    order = list(ours.members)
    previous = None
    for key in theirs.members:
        if key not in ours.members:
            order.insert(order.index(previous) + 1 if previous is not None else 0, key)
        previous = key
    lines = []
    for key in order:
        sides = (side.get(key) for side in (before, ours.members, theirs.members))
        text = merge(*sides, depth + 1, f"{path}/{key}")
        if text is not MISSING:
            lines.append("  " * (depth + 1) + json.dumps(key, ensure_ascii=False) + ": " + text)
    if not lines:
        return "{}"
    return "{\n" + ",\n".join(lines) + "\n" + "  " * depth + "}"


def read(path):
    with open(path, encoding="utf-8", newline="") as file:
        return file.read()


def parse(text):
    value = Value(text, skip(text, 0))
    if skip(text, value.end) != len(text):
        raise ValueError("text after the JSON value")
    return value


def main(base, ours, theirs):
    try:
        merged = merge(*(parse(read(path)) for path in (base, ours, theirs)), 0, "")
        with open(ours, "w", encoding="utf-8", newline="") as file:
            file.write(merged + "\n")
        return 0
    except (Conflict, ValueError, IndexError) as error:
        print(f"merge-json: {error}; merging as text", file=sys.stderr)
    labels = ["-L", "ours", "-L", "base", "-L", "theirs"]
    if subprocess.run(["git", "merge-file", "-q", *labels, ours, base, theirs], check=False).returncode:
        return 1
    try:
        parse(read(ours))
    except (Conflict, ValueError, IndexError) as error:
        print(f"merge-json: the text merge is not usable: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: merge-json.py BASE OURS THEIRS")
    sys.exit(main(*sys.argv[1:]))
