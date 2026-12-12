# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""Table operations: create, load, commit (and the commit that must conflict), rename, drop, register, paging,
short-lived keys, metrics, multi-table transactions, server-side scan planning."""

import time

import pytest

from conftest import need
from rest import Catalog, error_type, register_refused_in_managed, unique


def _meta(cat: Catalog, ns: list[str], name: str) -> dict:
    r = cat.load_table(ns, name)
    assert r.status_code == 200, r.text
    return r.json()


def _add_column(meta: dict, column: str) -> tuple[list, list]:
    """requirements + updates that add one long column to the current schema (what a client's
    `ALTER TABLE ADD COLUMN` sends): it asserts the last-assigned field id it read."""
    md = meta["metadata"]
    last = md["last-column-id"]
    current = next(s for s in md["schemas"] if s["schema-id"] == md["current-schema-id"])
    schema = {
        "type": "struct",
        "schema-id": max(s["schema-id"] for s in md["schemas"]) + 1,
        "fields": [*current["fields"], {"id": last + 1, "name": column, "required": False, "type": "long"}],
    }
    reqs = [{"type": "assert-table-uuid", "uuid": md["table-uuid"]},
            {"type": "assert-last-assigned-field-id", "last-assigned-field-id": last},
            {"type": "assert-current-schema-id", "current-schema-id": md["current-schema-id"]}]
    ups = [{"action": "add-schema", "schema": schema, "last-column-id": last + 1},
           {"action": "set-current-schema", "schema-id": -1}]
    return reqs, ups


@pytest.mark.ops("createTable", "loadTable", "tableExists", "dropTable")
def test_table_lifecycle(cat: Catalog, ns: list[str]) -> None:
    name = unique("t")
    r = cat.create_table(ns, name)
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["metadata-location"] and body["metadata"]["format-version"] in (1, 2, 3)
    assert _meta(cat, ns, name)["metadata"]["table-uuid"] == body["metadata"]["table-uuid"]
    assert cat.table_exists(ns, name).status_code == 204
    assert cat.drop_table(ns, name).status_code == 204
    assert cat.table_exists(ns, name).status_code == 404
    r = cat.load_table(ns, name)
    assert r.status_code == 404 and error_type(r) == "NoSuchTableException", r.text


@pytest.mark.ops("createTable")
def test_create_existing_table_conflicts(cat: Catalog, table: tuple[list[str], str]) -> None:
    r = cat.create_table(*table)
    assert r.status_code == 409 and error_type(r) == "AlreadyExistsException", r.text


@pytest.mark.ops("createTable")
def test_create_table_in_missing_namespace(cat: Catalog) -> None:
    r = cat.create_table([unique("nope")], "t")
    assert r.status_code == 404 and error_type(r) == "NoSuchNamespaceException", r.text


@pytest.mark.ops("createTable", "updateTable", "loadTable")
def test_staged_create_then_commit(cat: Catalog, ns: list[str]) -> None:
    name = unique("staged")
    r = cat.create_table(ns, name, stage=True)
    assert r.status_code == 200, r.text
    assert cat.table_exists(ns, name).status_code == 404, "a staged table must not exist before its commit"
    md = r.json()["metadata"]
    ups = [{"action": "assign-uuid", "uuid": md["table-uuid"]},
           {"action": "upgrade-format-version", "format-version": md["format-version"]},
           {"action": "add-schema", "schema": md["schemas"][0], "last-column-id": md["last-column-id"]},
           {"action": "set-current-schema", "schema-id": -1},
           {"action": "add-spec", "spec": {"spec-id": 0, "fields": []}},
           {"action": "set-default-spec", "spec-id": -1},
           {"action": "add-sort-order", "sort-order": {"order-id": 0, "fields": []}},
           {"action": "set-default-sort-order", "sort-order-id": -1},
           {"action": "set-location", "location": md["location"]}]
    r = cat.update_table(ns, name, [{"type": "assert-create"}], ups)
    assert r.status_code == 200, r.text
    assert _meta(cat, ns, name)["metadata"]["table-uuid"] == md["table-uuid"]


@pytest.mark.ops("updateTable", "loadTable")
def test_commit_schema_change(cat: Catalog, table: tuple[list[str], str]) -> None:
    reqs, ups = _add_column(_meta(cat, *table), "b")
    r = cat.update_table(*table, reqs, ups)
    assert r.status_code == 200, r.text
    md = _meta(cat, *table)["metadata"]
    current = next(s for s in md["schemas"] if s["schema-id"] == md["current-schema-id"])
    assert [f["name"] for f in current["fields"]] == ["id", "b"]
    assert r.json()["metadata-location"] == _meta(cat, *table)["metadata-location"]


@pytest.mark.ops("updateTable")
def test_concurrent_commit_conflicts(cat: Catalog, table: tuple[list[str], str]) -> None:
    """Two writers read the same metadata; the second commit must fail with 409 and change nothing."""
    seen = _meta(cat, *table)
    first = _add_column(seen, "from_a")
    second = _add_column(seen, "from_b")
    assert cat.update_table(*table, *first).status_code == 200
    r = cat.update_table(*table, *second)
    assert r.status_code == 409, r.text  # error.type is free text: Lakekeeper says CatalogCommitConflicts
    md = _meta(cat, *table)["metadata"]
    names = [f["name"] for s in md["schemas"] for f in s["fields"]]
    assert "from_a" in names and "from_b" not in names


@pytest.mark.ops("updateTable")
def test_commit_with_wrong_uuid_conflicts(cat: Catalog, table: tuple[list[str], str]) -> None:
    reqs = [{"type": "assert-table-uuid", "uuid": "00000000-0000-0000-0000-000000000000"}]
    ups = [{"action": "set-properties", "updates": {"k": "v"}}]
    r = cat.update_table(*table, reqs, ups)
    assert r.status_code == 409, r.text  # error.type is free text: Lakekeeper says CatalogCommitConflicts


@pytest.mark.ops("updateTable", "loadTable")
def test_commit_properties(cat: Catalog, table: tuple[list[str], str]) -> None:
    ups = [{"action": "set-properties", "updates": {"k": "v", "gone": "x"}}]
    assert cat.update_table(*table, [], ups).status_code == 200
    r = cat.update_table(*table, [], [{"action": "remove-properties", "removals": ["gone"]}])
    assert r.status_code == 200, r.text
    props = _meta(cat, *table)["metadata"].get("properties", {})
    assert props.get("k") == "v" and "gone" not in props


@pytest.mark.ops("loadTable", "updateTable")
def test_conditional_load(cat: Catalog, table: tuple[list[str], str]) -> None:
    """`If-None-Match` with a load's `ETag` answers `304` with no body; after a commit, `200` and a new `ETag`."""
    first = cat.load_table(*table)
    assert first.status_code == 200, first.text
    etag = first.headers.get("ETag")
    assert etag, "a table load carries an ETag"
    r = cat.load_table(*table, if_none_match=etag)
    assert r.status_code == 304 and not r.content, r.text
    assert r.headers.get("ETag") == etag
    assert cat.update_table(*table, [], [{"action": "set-properties", "updates": {"k": "v"}}]).status_code == 200
    r = cat.load_table(*table, if_none_match=etag)
    assert r.status_code == 200, r.text
    assert r.headers.get("ETag") and r.headers["ETag"] != etag


@pytest.mark.ops("renameTable", "tableExists", "loadTable")
def test_rename_table(cat: Catalog, table: tuple[list[str], str]) -> None:
    ns, name = table
    uuid_before = _meta(cat, ns, name)["metadata"]["table-uuid"]
    new = unique("renamed")
    r = cat.rename_table((ns, name), (ns, new))
    assert r.status_code == 204, r.text
    assert cat.table_exists(ns, name).status_code == 404
    assert _meta(cat, ns, new)["metadata"]["table-uuid"] == uuid_before


@pytest.mark.ops("renameTable")
def test_rename_onto_existing_conflicts(cat: Catalog, ns: list[str]) -> None:
    a, b = unique("a"), unique("b")
    assert cat.create_table(ns, a).status_code == 200 and cat.create_table(ns, b).status_code == 200
    r = cat.rename_table((ns, a), (ns, b))
    assert r.status_code == 409 and error_type(r) == "AlreadyExistsException", r.text


@pytest.mark.ops("renameTable")
def test_rename_missing_table(cat: Catalog, ns: list[str]) -> None:
    r = cat.rename_table((ns, unique("nope")), (ns, unique("x")))
    assert r.status_code == 404 and error_type(r) == "NoSuchTableException", r.text


@pytest.mark.ops("listTables", "tableExists", "dropTable")
def test_empty_namespace_and_missing_table(cat: Catalog, ns: list[str]) -> None:
    r = cat.list_tables(ns)
    assert r.status_code == 200 and r.json()["identifiers"] == [], r.text
    missing = unique("nope")
    assert cat.table_exists(ns, missing).status_code == 404
    r = cat.drop_table(ns, missing)
    assert r.status_code == 404 and error_type(r) == "NoSuchTableException", r.text
    r = cat.list_tables([unique("nope")])
    assert r.status_code == 404 and error_type(r) == "NoSuchNamespaceException", r.text


@pytest.mark.ops("listTables")
def test_list_tables_paging(cat: Catalog, ns: list[str]) -> None:
    names = sorted(unique(f"p{i}") for i in range(5))
    for n in names:
        assert cat.create_table(ns, n).status_code == 200
    seen, token, pages = [], None, 0
    while True:
        r = cat.list_tables(ns, pageSize=2, **({"pageToken": token} if token else {}))
        assert r.status_code == 200, r.text
        body = r.json()
        assert len(body["identifiers"]) <= 2, "pageSize ignored"
        seen += [i["name"] for i in body["identifiers"]]
        pages += 1
        token = body.get("next-page-token")
        if not token or pages > 10:
            break
    assert sorted(seen) == names and pages >= 3


@pytest.mark.ops("dropTable", "registerTable", "loadTable")
def test_register_table_from_metadata(cat: Catalog, ns: list[str]) -> None:
    src = unique("src")
    created = cat.create_table(ns, src).json()
    location = created["metadata-location"]
    # Unregister the source without deleting files: drop without purge keeps the metadata file.
    assert cat.drop_table(ns, src).status_code == 204
    dst = unique("registered")
    r = cat.register_table(ns, dst, location)
    if register_refused_in_managed(r):
        pytest.skip(f"register refused in a managed catalog (the warehouse is one): {r.text[:200]}")
    if r.status_code == 404 and cat.table_exists(ns, dst).status_code == 404:
        pytest.fail(f"register refused; the dropped table's metadata may have been deleted: {r.text[:300]}")
    assert r.status_code == 200, r.text
    assert _meta(cat, ns, dst)["metadata"]["table-uuid"] == created["metadata"]["table-uuid"]


@pytest.mark.ops("dropTable", "tableExists", "loadTable")
def test_drop_with_purge(cat: Catalog, ns: list[str]) -> None:
    """A table dropped with `purgeRequested` is gone at once. Whether its files are gone is not checked: the REST
    spec lets a catalog purge later (ours keeps them in the trash), and our managed catalog refuses
    `registerTable` for any metadata file, so a register refusal here would prove nothing about the purge."""
    name = unique("purged")
    created = cat.create_table(ns, name)
    assert created.status_code == 200, created.text
    assert cat.drop_table(ns, name, purge=True).status_code == 204
    assert cat.table_exists(ns, name).status_code == 404
    r = cat.load_table(ns, name)
    assert r.status_code == 404 and error_type(r) == "NoSuchTableException", r.text


@pytest.mark.ops("unregisterTable")
def test_unregister_table(cat: Catalog, table: tuple[list[str], str]) -> None:
    need(cat, "unregisterTable")
    assert cat.unregister_table(*table).status_code in (200, 204)
    assert cat.table_exists(*table).status_code == 404


@pytest.mark.ops("createTable", "loadTable")
def test_vended_credentials_on_load(cat: Catalog, ns: list[str]) -> None:
    # A catalog that vends keys advertises loadCredentials (Iceberg REST 1.7); one that does not answers a delegation
    # request without keys, as the spec allows.
    need(cat, "loadCredentials")
    name = unique("keys")
    r = cat.create_table(ns, name, delegate=True)
    assert r.status_code == 200, r.text
    r = cat.load_table(ns, name, delegate=True)
    assert r.status_code == 200, r.text
    body = r.json()
    config = body.get("config", {})
    creds = body.get("storage-credentials", [])
    keys = set(config) | {k for c in creds for k in c.get("config", {})}
    assert {"s3.access-key-id", "s3.secret-access-key", "s3.session-token"} <= keys, sorted(keys)


@pytest.mark.ops("loadCredentials")
def test_load_credentials(cat: Catalog, table: tuple[list[str], str]) -> None:
    need(cat, "loadCredentials")
    r = cat.load_credentials(*table)
    assert r.status_code == 200, r.text
    creds = r.json()["storage-credentials"]
    assert creds and all(c["prefix"] and c["config"] for c in creds)


@pytest.mark.ops("reportMetrics")
def test_report_metrics_accepted(cat: Catalog, table: tuple[list[str], str]) -> None:
    md = _meta(cat, *table)["metadata"]
    report = {
        "report-type": "scan-report",
        "table-name": ".".join([*table[0], table[1]]),
        "snapshot-id": -1,
        "filter": True,
        "schema-id": md["current-schema-id"],
        "projected-field-ids": [1],
        "projected-field-names": ["id"],
        "metrics": {"total-planning-duration": {"count": 1, "time-unit": "nanoseconds", "total-duration": 1000}},
    }
    r = cat.report_metrics(*table, report)
    assert r.status_code == 204, r.text


@pytest.mark.ops("commitTransaction", "loadTable")
def test_multi_table_transaction_all_or_nothing(cat: Catalog, ns: list[str]) -> None:
    a, b = unique("ta"), unique("tb")
    assert cat.create_table(ns, a).status_code == 200 and cat.create_table(ns, b).status_code == 200
    ma, mb = _meta(cat, ns, a)["metadata"], _meta(cat, ns, b)["metadata"]

    def change(name: str, uuid: str, key: str) -> dict:
        return {"identifier": {"namespace": ns, "name": name},
                "requirements": [{"type": "assert-table-uuid", "uuid": uuid}],
                "updates": [{"action": "set-properties", "updates": {key: "1"}}]}

    r = cat.commit_transaction([change(a, ma["table-uuid"], "ok"), change(b, mb["table-uuid"], "ok")])
    assert r.is_success, r.text  # the spec says 204; Lakekeeper v0.15.1 answers 200
    # One requirement fails: neither table may change.
    bad = change(b, "00000000-0000-0000-0000-000000000000", "bad")
    r = cat.commit_transaction([change(a, ma["table-uuid"], "bad"), bad])
    assert r.status_code == 409, r.text
    for n in (a, b):
        props = _meta(cat, ns, n)["metadata"].get("properties", {})
        assert props.get("ok") == "1" and "bad" not in props, (n, props)


@pytest.mark.ops("planTableScan", "fetchPlanningResult", "fetchScanTasks", "cancelPlanning")
def test_server_side_scan_planning(cat: Catalog, table: tuple[list[str], str]) -> None:
    need(cat, "planTableScan")
    r = cat.plan_scan(*table, {"snapshot-id": None, "select": ["id"], "case-sensitive": True})
    assert r.status_code == 200, r.text
    body = r.json()
    status = body["status"]
    if status == "submitted":
        need(cat, "fetchPlanningResult")
        for _ in range(50):
            body = cat.fetch_planning_result(*table, body["plan-id"]).json()
            if body["status"] != "submitted":
                break
            time.sleep(0.1)
        status = body["status"]
    assert status == "completed", body
    for task in body.get("plan-tasks", []):
        need(cat, "fetchScanTasks")
        assert cat.fetch_scan_tasks(*table, task).status_code == 200
    if "plan-id" in body and cat.advertises("cancelPlanning"):
        assert cat.cancel_planning(*table, body["plan-id"]).status_code in (204, 404)
