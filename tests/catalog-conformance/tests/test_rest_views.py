# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""View operations, functions and the deprecated token endpoint."""

import pytest

from conftest import need
from rest import Catalog, error_type, unique, view_version


@pytest.fixture(autouse=True)
def _views(cat: Catalog, request: pytest.FixtureRequest) -> None:
    if "view" in request.node.name:
        need(cat, "createView")


@pytest.mark.ops("createView", "loadView", "viewExists", "dropView", "listViews")
def test_view_lifecycle(cat: Catalog, ns: list[str]) -> None:
    name = unique("v")
    r = cat.create_view(ns, name)
    assert r.status_code == 200, r.text
    md = r.json()["metadata"]
    assert md["current-version-id"] == 1 and md["versions"][0]["representations"][0]["sql"] == "SELECT 1 AS id"
    assert cat.load_view(ns, name).json()["metadata"]["view-uuid"] == md["view-uuid"]
    assert cat.view_exists(ns, name).status_code == 204
    assert {"namespace": ns, "name": name} in cat.list_views(ns).json()["identifiers"]
    assert cat.drop_view(ns, name).status_code == 204
    r = cat.load_view(ns, name)
    assert r.status_code == 404 and error_type(r) == "NoSuchViewException", r.text


@pytest.mark.ops("createView")
def test_view_name_taken_by_table(cat: Catalog, table: tuple[list[str], str]) -> None:
    r = cat.create_view(*table)
    assert r.status_code == 409 and error_type(r) == "AlreadyExistsException", r.text


@pytest.mark.ops("replaceView", "loadView")
def test_replace_view_sql(cat: Catalog, ns: list[str]) -> None:
    name = unique("v")
    md = cat.create_view(ns, name).json()["metadata"]
    ups = [{"action": "add-view-version", "view-version": view_version(2, ns, "SELECT 2 AS id")},
           {"action": "set-current-view-version", "view-version-id": -1}]
    r = cat.replace_view(ns, name, [{"type": "assert-view-uuid", "uuid": md["view-uuid"]}], ups)
    assert r.status_code == 200, r.text
    md = cat.load_view(ns, name).json()["metadata"]
    current = next(v for v in md["versions"] if v["version-id"] == md["current-version-id"])
    assert current["representations"][0]["sql"] == "SELECT 2 AS id"


@pytest.mark.ops("renameView", "viewExists")
def test_rename_view(cat: Catalog, ns: list[str]) -> None:
    name, new = unique("v"), unique("v2")
    assert cat.create_view(ns, name).status_code == 200
    assert cat.rename_view((ns, name), (ns, new)).status_code == 204
    assert cat.view_exists(ns, name).status_code == 404 and cat.view_exists(ns, new).status_code == 204


@pytest.mark.ops("registerView")
def test_register_view(cat: Catalog, ns: list[str]) -> None:
    need(cat, "registerView")
    name = unique("v")
    location = cat.create_view(ns, name).json()["metadata-location"]
    assert cat.drop_view(ns, name).status_code == 204
    r = cat.register_view(ns, unique("vr"), location)
    assert r.status_code == 200, r.text


@pytest.mark.ops("listViews")
def test_list_views_paging(cat: Catalog, ns: list[str]) -> None:
    names = sorted(unique(f"v{i}") for i in range(5))
    for n in names:
        assert cat.create_view(ns, n).status_code == 200
    seen, token, pages = [], None, 0
    while True:
        r = cat.list_views(ns, pageSize=2, **({"pageToken": token} if token else {}))
        assert r.status_code == 200, r.text
        body = r.json()
        assert len(body["identifiers"]) <= 2, "pageSize ignored"
        seen += [i["name"] for i in body["identifiers"]]
        pages += 1
        token = body.get("next-page-token")
        if not token or pages > 10:
            break
    assert sorted(seen) == names and pages >= 3


@pytest.mark.ops("listFunctions", "loadFunction")
def test_functions(cat: Catalog, ns: list[str]) -> None:
    need(cat, "listFunctions", "loadFunction")
    assert cat.list_functions(ns).status_code == 200
    assert cat.load_function(ns, unique("nope")).status_code == 404
