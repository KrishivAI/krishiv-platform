# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The same catalog through PyIceberg: data written and read back through vended keys, and a client-side
optimistic-concurrency conflict. These are the tests a stranger's first session runs (phase-1 exit check)."""

from __future__ import annotations

import os

import pyarrow as pa
import pytest
from pyiceberg.catalog import load_catalog
from pyiceberg.exceptions import CommitFailedException

from conftest import need
from rest import Catalog, unique


@pytest.fixture(scope="module")
def py(cat: Catalog):  # noqa: ANN201
    props = {"type": "rest", "uri": cat.uri, "header.X-Iceberg-Access-Delegation": "vended-credentials"}
    if cat.warehouse:
        props["warehouse"] = cat.warehouse
    if cat.token:
        props["token"] = cat.token
    # A local MinIO needs path-style access; endpoint override only when the server's config does not carry it.
    if os.environ.get("S3_ENDPOINT"):
        props["s3.endpoint"] = os.environ["S3_ENDPOINT"]
    return load_catalog("conf", **props)


SCHEMA = pa.schema([pa.field("id", pa.int64()), pa.field("name", pa.string())])


@pytest.mark.ops("createTable", "updateTable", "loadTable")
def test_append_and_read_back(py, cat: Catalog, ns: list[str]) -> None:  # noqa: ANN001
    need(cat, "createTable", "updateTable", "loadTable")  # PyIceberg's own calls, not through rest.py
    if os.environ.get("CONFORMANCE_NO_STORE"):
        pytest.skip("no object store: set S3_ENDPOINT to one the catalog's keys are good for")
    t = py.create_table((*ns, unique("pt")), schema=SCHEMA)
    # The write goes through the keys the catalog vends (no key in the environment is passed to PyIceberg).
    assert "s3.access-key-id" in t.io.properties, "no vended write keys in the load answer"
    t.append(pa.table({"id": [1, 2, 3], "name": ["a", "b", "c"]}, schema=SCHEMA))
    t.append(pa.table({"id": [4], "name": ["d"]}, schema=SCHEMA))
    again = py.load_table(t.name())
    assert len(again.history()) == 2
    rows = again.scan().to_arrow().sort_by("id")
    assert rows.column("id").to_pylist() == [1, 2, 3, 4]


@pytest.mark.ops("updateTable", "loadTable")
def test_concurrent_schema_change_conflicts(py, cat: Catalog, ns: list[str]) -> None:  # noqa: ANN001
    need(cat, "createTable", "updateTable", "loadTable")  # PyIceberg's own calls, not through rest.py
    from pyiceberg.types import LongType

    t = py.create_table((*ns, unique("pc")), schema=SCHEMA)
    a, b = py.load_table(t.name()), py.load_table(t.name())
    with a.update_schema() as s:
        s.add_column("from_a", LongType())
    with pytest.raises(CommitFailedException):
        with b.update_schema() as s:
            s.add_column("from_b", LongType())


@pytest.mark.ops("renameTable", "dropTable", "listTables")
def test_rename_and_drop(py, cat: Catalog, ns: list[str]) -> None:  # noqa: ANN001
    need(cat, "createTable", "renameTable", "dropTable", "listTables")  # PyIceberg's own calls, not through rest.py
    src, dst = (*ns, unique("pr")), (*ns, unique("prn"))
    py.create_table(src, schema=SCHEMA)
    py.rename_table(src, dst)
    names = {i[-1] for i in py.list_tables(tuple(ns))}
    assert dst[-1] in names and src[-1] not in names
    py.drop_table(dst)
    assert dst[-1] not in {i[-1] for i in py.list_tables(tuple(ns))}
