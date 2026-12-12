# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""Fixtures and the operation-coverage report (S6 section 2's kill line: fewer than 20 operations exercised by tests
that pass against the reference catalog means the home-made suite is dropped)."""

from __future__ import annotations

import json
import os
from collections import defaultdict
from pathlib import Path

import pytest

from rest import ALL_OPERATIONS, Catalog, unique

KILL_LINE = 20
_EXPECTED = pytest.StashKey[list[str]]()
_results: dict[str, list[tuple[str, str]]] = defaultdict(list)  # operation -> [(test id, outcome)]


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line("markers", "ops(*operation_ids): spec operations the test exercises")
    # Read once here, so a typo in the expected file stops the run before any test.
    config.stash[_EXPECTED] = _expected()


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call):  # noqa: ANN001, ANN201
    outcome = yield
    rep = outcome.get_result()
    marker = item.get_closest_marker("ops")
    if marker is None:
        return
    # A test counts once: its call phase, or its setup phase when it was skipped or errored there.
    if rep.when == "call" or (rep.when == "setup" and not rep.passed):
        for op in marker.args:
            assert op in ALL_OPERATIONS, f"unknown operation {op!r} in {item.nodeid}"
            _results[op].append((item.nodeid, rep.outcome))


def _expected() -> list[str]:
    """The operations this target must exercise with passing tests (`CONFORMANCE_EXPECTED`, one per line, `#`
    comments): an expected operation that only skips, because the server stopped advertising it, fails the run."""
    path = os.environ.get("CONFORMANCE_EXPECTED")
    if not path:
        return []
    ops = [line.split("#", 1)[0].strip() for line in Path(path).read_text().splitlines()]
    ops = [op for op in ops if op]
    unknown = [op for op in ops if op not in ALL_OPERATIONS]
    if unknown:
        raise pytest.UsageError(f"{path}: unknown operations {' '.join(unknown)}")
    return ops


def _coverage(config: pytest.Config) -> dict:
    # A skipped test (an operation the server does not advertise) counts neither way.
    exercised = sorted(op for op, rs in _results.items()
                       if any(o == "passed" for _, o in rs) and not any(o == "failed" for _, o in rs))
    partly = sorted(op for op, rs in _results.items()
                    if any(o == "passed" for _, o in rs) and any(o == "failed" for _, o in rs))
    failed = sorted(op for op, rs in _results.items() if any(o == "failed" for _, o in rs))
    untested = [op for op in ALL_OPERATIONS if not any(o == "passed" for _, o in _results.get(op, []))]
    missing = [op for op in config.stash[_EXPECTED] if op not in exercised]
    return {"exercised": exercised, "partly": partly, "failed": failed, "untested": untested, "missing": missing}


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    if _coverage(session.config)["missing"] and exitstatus == pytest.ExitCode.OK:
        session.exitstatus = pytest.ExitCode.TESTS_FAILED


def pytest_terminal_summary(terminalreporter, exitstatus, config) -> None:  # noqa: ANN001
    c = _coverage(config)
    exercised, partly, failed, untested, missing = (c[k] for k in ("exercised", "partly", "failed", "untested",
                                                                   "missing"))
    tr = terminalreporter
    tr.section("catalog conformance: operation coverage")
    tr.write_line(f"target: {os.environ.get('CATALOG_URI', '?')}  warehouse: {os.environ.get('CATALOG_WAREHOUSE', '')}")
    tr.write_line(f"operations in the spec: {len(ALL_OPERATIONS)}")
    tr.write_line(f"exercised, every test passing: {len(exercised)}: {' '.join(exercised)}")
    tr.write_line(f"exercised, some test failing: {len(partly)}: {' '.join(partly)}")
    tr.write_line(f"with a failing test: {' '.join(failed) or '-'}")
    tr.write_line(f"not exercised by a passing test: {' '.join(untested) or '-'}")
    if os.environ.get("CONFORMANCE_EXPECTED"):
        tr.write_line(f"expected ({os.environ['CONFORMANCE_EXPECTED']}) but not exercised by passing tests only: "
                      f"{' '.join(missing) or '-'}", red=bool(missing))
    passed_any = len(exercised) + len(partly)
    verdict = "not crossed" if passed_any >= KILL_LINE else "CROSSED"
    tr.write_line(f"kill line (>= {KILL_LINE} operations exercised by passing tests): {verdict} ({passed_any})")
    out = Path(os.environ.get("CONFORMANCE_REPORT", "report/coverage.json"))
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"target": os.environ.get("CATALOG_URI"), "exercised": exercised, "partly": partly,
                               "failed": failed, "untested": untested, "missing_expected": missing,
                               "kill_line": verdict,
                               "results": {k: v for k, v in sorted(_results.items())}}, indent=2) + "\n")


@pytest.fixture(scope="session")
def cat() -> Catalog:
    if "CATALOG_URI" not in os.environ:
        pytest.skip("CATALOG_URI is not set (see README.md)")
    c = Catalog()
    r = c.get_config()
    assert r.status_code == 200, r.text
    return c


@pytest.fixture
def ns(cat: Catalog):  # noqa: ANN201
    name = [unique("conf")]
    r = cat.create_namespace(name)
    assert r.status_code == 200, r.text
    yield name
    # Best effort: views and tables first, so the namespace is empty; a failure here does not fail the test.
    # Each call is checked against `endpoints` here, so a teardown never raises the guard's skip.
    views = cat.list_views(name).json().get("identifiers", []) if cat.advertises("listViews") else []
    for v in views if cat.advertises("dropView") else []:
        cat.drop_view(v["namespace"], v["name"])
    tables = cat.list_tables(name).json().get("identifiers", []) if cat.advertises("listTables") else []
    for t in tables if cat.advertises("dropTable") else []:
        cat.drop_table(t["namespace"], t["name"], purge=True)
    if cat.advertises("dropNamespace"):
        cat.drop_namespace(name)


@pytest.fixture
def table(cat: Catalog, ns: list[str]) -> tuple[list[str], str]:
    name = unique("t")
    r = cat.create_table(ns, name)
    assert r.status_code == 200, r.text
    return ns, name


def need(cat: Catalog, *operations: str) -> None:
    """Skip, so the operation counts as not exercised, when the server does not advertise it."""
    missing = [op for op in operations if not cat.advertises(op)]
    if missing:
        pytest.skip(f"not advertised in config endpoints: {' '.join(missing)}")
