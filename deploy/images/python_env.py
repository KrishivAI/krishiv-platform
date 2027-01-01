# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Checks the licences of the packages of one environment of a Python image (python-image.sh runs it with `-I`).

Every installed package must be in the list with its version and its licence, the licence must be one
`licensing.toml` allows, the package's own metadata must not name another, and the package must carry a licence text.

Usage: python3 -I python_env.py SITE_PACKAGES LIST LICENSING_TOML
"""

import email.parser
import re
import sys
import tomllib
from pathlib import Path

LICENCE_TEXT = re.compile(r"(licen[cs]e|copying|notice|copyright)", re.IGNORECASE)


def normal(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def read_list(path):
    """`{name: (version, licence)}` of the list's lines: `name version SPDX-expression`."""
    listed = {}
    for line in path.read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            name, version, licence = line.split(maxsplit=2)
            listed[name] = (version, licence.strip())
    return listed


def allows(expression, allowed):
    """Whether an expression without brackets is met by allowed licences: one side of an OR, every part of an AND."""
    return any(
        all(part.strip() in allowed for part in choice.split(" AND "))
        for choice in expression.split(" OR ")
    )


def problems(site, listed, allowed):
    found = []
    packages = sorted(site.glob("*.dist-info"))
    if not packages:
        return [f"no package in {site}"]
    for info in packages:
        metadata = email.parser.Parser().parsestr((info / "METADATA").read_text(encoding="utf-8"))
        name, version = normal(metadata["Name"]), metadata["Version"]
        if name not in listed:
            found.append(f"{name} {version} is not on the licence list")
            continue
        known, licence = listed[name]
        if known != version:
            found.append(f"{name} is {version}, the licence list says {known}: read its licence again")
        if not allows(licence, allowed):
            found.append(f"{name}: licensing.toml does not allow {licence}")
        stated = metadata["License-Expression"]
        if stated and stated != licence:
            found.append(f"{name}: its metadata says {stated}, the licence list {licence}")
        texts = (path for path in info.rglob("*") if path.is_file())
        if not any(LICENCE_TEXT.search(path.name) and path.stat().st_size for path in texts):
            found.append(f"{name} carries no licence text")
    return found


def main():
    site, listed, licensing = (Path(argument) for argument in sys.argv[1:4])
    allowed = set(tomllib.loads(licensing.read_text())["allowed"])
    found = problems(site, read_list(listed), allowed)
    for line in found:
        print(f"python_env.py: {line}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
