# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""Config and namespace operations."""

import pytest

from rest import Catalog, error_type, nested_namespace_refused, unique


@pytest.mark.ops("getConfig")
def test_config_has_defaults_and_overrides(cat: Catalog) -> None:
    r = cat.get_config()
    assert r.status_code == 200
    body = r.json()
    assert isinstance(body["defaults"], dict) and isinstance(body["overrides"], dict)


@pytest.mark.ops("createNamespace", "loadNamespaceMetadata", "namespaceExists", "dropNamespace")
def test_namespace_lifecycle(cat: Catalog) -> None:
    name = [unique("conf")]
    r = cat.create_namespace(name, {"owner": "conf"})
    assert r.status_code == 200, r.text
    assert r.json()["namespace"] == name
    r = cat.load_namespace(name)
    assert r.status_code == 200 and r.json()["properties"].get("owner") == "conf", r.text
    assert cat.namespace_exists(name).status_code == 204
    assert cat.drop_namespace(name).status_code == 204
    assert cat.namespace_exists(name).status_code == 404
    r = cat.load_namespace(name)
    assert r.status_code == 404 and error_type(r) == "NoSuchNamespaceException", r.text


@pytest.mark.ops("createNamespace")
def test_create_existing_namespace_conflicts(cat: Catalog, ns: list[str]) -> None:
    r = cat.create_namespace(ns)
    assert r.status_code == 409 and error_type(r) == "AlreadyExistsException", r.text


@pytest.mark.ops("listNamespaces")
def test_list_namespaces_finds_created(cat: Catalog, ns: list[str]) -> None:
    seen, token, pages = [], None, 0
    while True:
        r = cat.list_namespaces(**({"pageToken": token} if token else {}))
        assert r.status_code == 200, r.text
        body = r.json()
        seen += body["namespaces"]
        pages += 1
        token = body.get("next-page-token")
        if not token or pages > 50:
            break
    assert ns in seen


@pytest.mark.ops("loadNamespaceMetadata", "namespaceExists", "dropNamespace")
def test_missing_namespace_not_found(cat: Catalog) -> None:
    name = [unique("nope")]
    assert cat.namespace_exists(name).status_code == 404
    r = cat.drop_namespace(name)
    assert r.status_code == 404 and error_type(r) == "NoSuchNamespaceException", r.text


@pytest.mark.ops("createNamespace", "listNamespaces")
def test_nested_namespace_listed_under_parent(cat: Catalog, ns: list[str]) -> None:
    child = [*ns, "child"]
    r = cat.create_namespace(child)
    if nested_namespace_refused(r):
        pytest.skip(f"nested namespaces refused: {r.text[:200]}")
    assert r.status_code == 200, r.text
    try:
        r = cat.list_namespaces(parent=ns)
        assert r.status_code == 200, r.text
        assert child in r.json()["namespaces"]
    finally:
        cat.drop_namespace(child)


@pytest.mark.ops("dropNamespace")
def test_drop_non_empty_namespace_refused(cat: Catalog, table: tuple[list[str], str]) -> None:
    r = cat.drop_namespace(table[0])
    assert r.status_code == 409 and error_type(r) == "NamespaceNotEmptyException", r.text


@pytest.mark.ops("updateProperties", "loadNamespaceMetadata")
def test_update_properties(cat: Catalog) -> None:
    name = [unique("conf")]
    assert cat.create_namespace(name, {"a": "1", "b": "2"}).status_code == 200
    try:
        r = cat.update_properties(name, {"c": "3"}, ["a", "missing"])
        assert r.status_code == 200, r.text
        body = r.json()
        assert body["updated"] == ["c"] and body["removed"] == ["a"] and body.get("missing") == ["missing"]
        props = cat.load_namespace(name).json()["properties"]
        assert props.get("c") == "3" and "a" not in props and props.get("b") == "2"
    finally:
        cat.drop_namespace(name)


@pytest.mark.ops("updateProperties")
def test_update_and_remove_same_key_refused(cat: Catalog, ns: list[str]) -> None:
    """Spec: 422 when a key is in both updates and removals (Lakekeeper v0.15.1 accepts it: a finding)."""
    r = cat.update_properties(ns, {"b": "x"}, ["b"])
    assert r.status_code == 422 and error_type(r) == "UnprocessableEntityException", r.text


@pytest.mark.ops("listNamespaces")
def test_list_namespaces_paging(cat: Catalog) -> None:
    parent = [unique("confp")]
    assert cat.create_namespace(parent).status_code == 200
    children = [[*parent, f"c{i}"] for i in range(5)]
    try:
        for c in children:
            r = cat.create_namespace(c)
            if nested_namespace_refused(r):
                pytest.skip("nested namespaces refused; paging is checked on tables instead")
        seen, token, pages = [], None, 0
        while True:
            params = {"pageSize": 2} | ({"pageToken": token} if token else {})
            r = cat.list_namespaces(parent=parent, **params)
            assert r.status_code == 200, r.text
            body = r.json()
            assert len(body["namespaces"]) <= 2, "pageSize ignored"
            seen += body["namespaces"]
            pages += 1
            token = body.get("next-page-token")
            if not token or pages > 10:
                break
        assert sorted(seen) == sorted(children) and pages >= 3
    finally:
        for c in children:
            cat.drop_namespace(c)
        cat.drop_namespace(parent)
