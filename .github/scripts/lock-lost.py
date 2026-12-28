#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Names the dependency updates of a branch that a merge dropped from Cargo.lock.

sync-main.sh takes main's Cargo.lock and lets cargo add what is missing. That keeps the lock file valid, but an update
the branch made in the lock file only (`cargo update`) is gone, and no check fails.

A package counts when the branch replaced a version of it, the merged file does not have the new version, and it has
either the replaced one again or only older compatible ones.

Usage: lock-lost.py FORK BRANCH MERGED   (three lock files; prints one `cargo update` command per dropped update)
"""

import re
import sys

FIELD = re.compile(r'(name|version|source) = "(.*)"')


def packages(path):
    """The (version, source) pairs of each package name. Read by line: cargo writes one field per line."""
    found = {}
    with open(path, encoding="utf-8") as lock:
        for block in lock.read().split("[[package]]\n")[1:]:
            fields = dict(m.groups() for m in map(FIELD.fullmatch, block.splitlines()) if m)
            found.setdefault(fields["name"], set()).add((fields["version"], fields.get("source", "")))
    return found


def order(version):
    """A sort key: the three numbers, a release after its pre-releases, and those by their parts."""
    core, _, pre = version.partition("+")[0].partition("-")
    parts = [(0, int(p), "") if p.isdigit() else (1, 0, p) for p in pre.split(".")] if pre else []
    return [int(n) for n in core.split(".")], not pre, parts


def series(version):
    """What cargo treats as compatible: 1.x, 0.3.x, 0.0.3."""
    numbers = order(version)[0]
    for i, number in enumerate(numbers):
        if number:
            return numbers[: i + 1]
    return numbers


def lost(fork, branch, merged):
    """(name, the package the merged file has, the branch's) of each dropped update."""
    for name in sorted(fork.keys() & branch.keys() & merged.keys()):
        replaced = fork[name] - branch[name]
        if not replaced:
            continue
        for new in sorted(branch[name] - fork[name] - merged[name], key=lambda p: order(p[0])):
            back = replaced & merged[name]
            compatible = {p for p in merged[name] if series(p[0]) == series(new[0])}
            older = compatible if all(order(p[0]) < order(new[0]) for p in compatible) else set()
            if back or older:
                # The one to update: of the same series when there is one.
                yield name, max(back & compatible or older or back, key=lambda p: order(p[0])), new


def main():
    fork, branch, merged = map(packages, sys.argv[1:4])
    for name, have, new in lost(fork, branch, merged):
        # A git package keeps its version when its commit changes: the commit is what to go to.
        commit = new[1].partition("#")[2] if new[1].startswith("git+") else ""
        print(f"cargo update -p {name}@{have[0]} --precise {commit or new[0]}")


if __name__ == "__main__":
    main()
