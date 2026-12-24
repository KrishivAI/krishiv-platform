# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""A thin Iceberg REST client: one method per call, no client library in between.

Paths and operationIds are those of apache/iceberg `open-api/rest-catalog-open-api.yaml` (main, read 2026-11-27).
"""

from __future__ import annotations

import os
import time
import uuid
from dataclasses import dataclass, field
from urllib.parse import quote

import httpx
import pytest

# Every operation of the specification (35 on main, 2026-11-27). The kill line counts against this list.
ALL_OPERATIONS = (
    "getConfig getToken listNamespaces createNamespace loadNamespaceMetadata namespaceExists dropNamespace "
    "updateProperties listTables createTable listFunctions loadFunction planTableScan fetchPlanningResult "
    "cancelPlanning fetchScanTasks registerTable loadTable updateTable dropTable tableExists unregisterTable "
    "loadCredentials signRequest renameTable reportMetrics commitTransaction listViews createView loadView "
    "replaceView dropView viewExists renameView registerView"
).split()

# Endpoint strings as servers advertise them in the config response's `endpoints` (spec: "METHOD /v1/{prefix}/...").
ENDPOINTS = {
    "listNamespaces": "GET /v1/{prefix}/namespaces",
    "createNamespace": "POST /v1/{prefix}/namespaces",
    "loadNamespaceMetadata": "GET /v1/{prefix}/namespaces/{namespace}",
    "namespaceExists": "HEAD /v1/{prefix}/namespaces/{namespace}",
    "dropNamespace": "DELETE /v1/{prefix}/namespaces/{namespace}",
    "updateProperties": "POST /v1/{prefix}/namespaces/{namespace}/properties",
    "listTables": "GET /v1/{prefix}/namespaces/{namespace}/tables",
    "createTable": "POST /v1/{prefix}/namespaces/{namespace}/tables",
    "loadTable": "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "updateTable": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "dropTable": "DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "tableExists": "HEAD /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "registerTable": "POST /v1/{prefix}/namespaces/{namespace}/register",
    "unregisterTable": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/unregister",
    "loadCredentials": "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
    "signRequest": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/sign",
    "reportMetrics": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/metrics",
    "renameTable": "POST /v1/{prefix}/tables/rename",
    "commitTransaction": "POST /v1/{prefix}/transactions/commit",
    "planTableScan": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/plan",
    "fetchPlanningResult": "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/plan/{plan-id}",
    "cancelPlanning": "DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}/plan/{plan-id}",
    "fetchScanTasks": "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/tasks",
    "listViews": "GET /v1/{prefix}/namespaces/{namespace}/views",
    "createView": "POST /v1/{prefix}/namespaces/{namespace}/views",
    "loadView": "GET /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "replaceView": "POST /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "dropView": "DELETE /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "viewExists": "HEAD /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "renameView": "POST /v1/{prefix}/views/rename",
    "registerView": "POST /v1/{prefix}/namespaces/{namespace}/register-view",
    "listFunctions": "GET /v1/{prefix}/namespaces/{namespace}/functions",
    "loadFunction": "GET /v1/{prefix}/namespaces/{namespace}/functions/{function}",
}

UNIT_SEPARATOR = "\x1f"


def unique(stem: str) -> str:
    """A name no earlier run used, so runs need no cleanup to be repeatable."""
    return f"{stem}_{uuid.uuid4().hex[:10]}"


def ns_path(ns: list[str]) -> str:
    return quote(UNIT_SEPARATOR.join(ns), safe="")


def long_schema(*names: str) -> dict:
    fields = [{"id": i + 1, "name": n, "required": False, "type": "long"} for i, n in enumerate(names or ("id",))]
    return {"type": "struct", "schema-id": 0, "fields": fields}


@dataclass
class Catalog:
    """Configuration from the environment; see README.md."""

    uri: str = field(default_factory=lambda: os.environ["CATALOG_URI"].rstrip("/"))
    warehouse: str = field(default_factory=lambda: os.environ.get("CATALOG_WAREHOUSE", ""))
    token: str = field(default_factory=lambda: os.environ.get("CATALOG_TOKEN", ""))
    prefix: str = ""
    endpoints: set[str] | None = None
    defaults: dict = field(default_factory=dict)

    def __post_init__(self) -> None:
        headers = {"Authorization": f"Bearer {self.token}"} if self.token else {}
        self.http = httpx.Client(base_url=self.uri, headers=headers, timeout=30.0)

    # --- config -----------------------------------------------------------------------------------------------
    def get_config(self) -> httpx.Response:
        params = {"warehouse": self.warehouse} if self.warehouse else {}
        r = self.http.get("/v1/config", params=params)
        if r.status_code == 200:
            body = r.json()
            self.defaults = body.get("defaults", {})
            overrides = body.get("overrides", {})
            self.prefix = overrides.get("prefix", self.defaults.get("prefix", ""))
            eps = body.get("endpoints")
            self.endpoints = set(eps) if eps is not None else None
        return r

    def advertises(self, operation: str) -> bool:
        """A server without an `endpoints` list advertises the spec's default set (spec: config `endpoints`)."""
        if self.endpoints is None:
            return operation in {  # the 14 defaults of iceberg-core 1.12.0's RESTSessionCatalog.DEFAULT_ENDPOINTS
                "listNamespaces", "loadNamespaceMetadata", "createNamespace", "updateProperties", "dropNamespace",
                "listTables", "loadTable", "createTable", "updateTable", "dropTable", "renameTable", "registerTable",
                "reportMetrics", "commitTransaction",
            }
        return ENDPOINTS[operation] in self.endpoints

    def _p(self, rest: str) -> str:
        return f"/v1/{self.prefix}/{rest}" if self.prefix else f"/v1/{rest}"

    # --- namespaces ---------------------------------------------------------------------------------------------
    def list_namespaces(self, parent: list[str] | None = None, **page) -> httpx.Response:
        params = dict(page)
        if parent:
            params["parent"] = UNIT_SEPARATOR.join(parent)
        return self.http.get(self._p("namespaces"), params=params)

    def create_namespace(self, ns: list[str], props: dict | None = None) -> httpx.Response:
        return self.http.post(self._p("namespaces"), json={"namespace": ns, "properties": props or {}})

    def load_namespace(self, ns: list[str]) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}"))

    def namespace_exists(self, ns: list[str]) -> httpx.Response:
        return self.http.head(self._p(f"namespaces/{ns_path(ns)}"))

    def drop_namespace(self, ns: list[str]) -> httpx.Response:
        return self.http.delete(self._p(f"namespaces/{ns_path(ns)}"))

    def update_properties(self, ns: list[str], updates: dict, removals: list[str]) -> httpx.Response:
        return self.http.post(
            self._p(f"namespaces/{ns_path(ns)}/properties"), json={"updates": updates, "removals": removals}
        )

    # --- tables -------------------------------------------------------------------------------------------------
    def list_tables(self, ns: list[str], **page) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/tables"), params=page)

    def create_table(self, ns: list[str], name: str, schema: dict | None = None, delegate: bool = False,
                     stage: bool = False) -> httpx.Response:
        body = {"name": name, "schema": schema or long_schema(), "stage-create": stage}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables"), json=body, headers=self._dh(delegate))

    def load_table(self, ns: list[str], name: str, delegate: bool = False,
                   if_none_match: str | None = None) -> httpx.Response:
        """`if_none_match`: the `ETag` of an earlier load; the conditional load answers `304` while it holds."""
        headers = self._dh(delegate) | ({"If-None-Match": if_none_match} if if_none_match else {})
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}"), headers=headers)

    def table_exists(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.head(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}"))

    def update_table(self, ns: list[str], name: str, requirements: list, updates: list) -> httpx.Response:
        body = {"requirements": requirements, "updates": updates}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}"), json=body)

    def drop_table(self, ns: list[str], name: str, purge: bool = False) -> httpx.Response:
        params = {"purgeRequested": "true"} if purge else {}
        return self.http.delete(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}"), params=params)

    def register_table(self, ns: list[str], name: str, metadata_location: str) -> httpx.Response:
        body = {"name": name, "metadata-location": metadata_location}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/register"), json=body)

    def unregister_table(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/unregister"), json={})

    def load_credentials(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/credentials"))

    def rename_table(self, src: tuple[list[str], str], dst: tuple[list[str], str]) -> httpx.Response:
        body = {"source": {"namespace": src[0], "name": src[1]}, "destination": {"namespace": dst[0], "name": dst[1]}}
        return self.http.post(self._p("tables/rename"), json=body)

    def report_metrics(self, ns: list[str], name: str, report: dict) -> httpx.Response:
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/metrics"), json=report)

    def commit_transaction(self, changes: list[dict]) -> httpx.Response:
        return self.http.post(self._p("transactions/commit"), json={"table-changes": changes})

    def plan_scan(self, ns: list[str], name: str, body: dict) -> httpx.Response:
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/plan"), json=body)

    def fetch_planning_result(self, ns: list[str], name: str, plan_id: str) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/plan/{quote(plan_id)}"))

    def cancel_planning(self, ns: list[str], name: str, plan_id: str) -> httpx.Response:
        return self.http.delete(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/plan/{quote(plan_id)}"))

    def fetch_scan_tasks(self, ns: list[str], name: str, plan_task: str) -> httpx.Response:
        body = {"plan-task": plan_task}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/tables/{quote(name)}/tasks"), json=body)

    # --- views --------------------------------------------------------------------------------------------------
    def list_views(self, ns: list[str], **page) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/views"), params=page)

    def create_view(self, ns: list[str], name: str, sql: str = "SELECT 1 AS id") -> httpx.Response:
        body = {
            "name": name,
            "schema": long_schema(),
            "view-version": view_version(1, ns, sql),
            "properties": {},
        }
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/views"), json=body)

    def load_view(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/views/{quote(name)}"))

    def view_exists(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.head(self._p(f"namespaces/{ns_path(ns)}/views/{quote(name)}"))

    def replace_view(self, ns: list[str], name: str, requirements: list, updates: list) -> httpx.Response:
        body = {"requirements": requirements, "updates": updates}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/views/{quote(name)}"), json=body)

    def drop_view(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.delete(self._p(f"namespaces/{ns_path(ns)}/views/{quote(name)}"))

    def rename_view(self, src: tuple[list[str], str], dst: tuple[list[str], str]) -> httpx.Response:
        body = {"source": {"namespace": src[0], "name": src[1]}, "destination": {"namespace": dst[0], "name": dst[1]}}
        return self.http.post(self._p("views/rename"), json=body)

    def register_view(self, ns: list[str], name: str, metadata_location: str) -> httpx.Response:
        body = {"name": name, "metadata-location": metadata_location}
        return self.http.post(self._p(f"namespaces/{ns_path(ns)}/register-view"), json=body)

    # --- functions ----------------------------------------------------------------------------------------------
    def list_functions(self, ns: list[str]) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/functions"))

    def load_function(self, ns: list[str], name: str) -> httpx.Response:
        return self.http.get(self._p(f"namespaces/{ns_path(ns)}/functions/{quote(name)}"))

    @staticmethod
    def _dh(delegate: bool) -> dict:
        return {"X-Iceberg-Access-Delegation": "vended-credentials"} if delegate else {}


# The operation each request method sends. A call to one the server does not advertise skips the test (so it
# counts as not exercised) instead of failing on a 404 or 405: setup calls such as a rename test's createTable
# included, which a test's `ops` marker does not name.
OPERATION_OF = {
    "list_namespaces": "listNamespaces", "create_namespace": "createNamespace",
    "load_namespace": "loadNamespaceMetadata", "namespace_exists": "namespaceExists",
    "drop_namespace": "dropNamespace", "update_properties": "updateProperties",
    "list_tables": "listTables", "create_table": "createTable", "load_table": "loadTable",
    "table_exists": "tableExists", "update_table": "updateTable", "drop_table": "dropTable",
    "register_table": "registerTable", "unregister_table": "unregisterTable",
    "load_credentials": "loadCredentials", "rename_table": "renameTable", "report_metrics": "reportMetrics",
    "commit_transaction": "commitTransaction", "plan_scan": "planTableScan",
    "fetch_planning_result": "fetchPlanningResult", "cancel_planning": "cancelPlanning",
    "fetch_scan_tasks": "fetchScanTasks", "list_views": "listViews", "create_view": "createView",
    "load_view": "loadView", "view_exists": "viewExists", "replace_view": "replaceView", "drop_view": "dropView",
    "rename_view": "renameView", "register_view": "registerView", "list_functions": "listFunctions",
    "load_function": "loadFunction",
}


def _advertised_only(method_name: str, operation: str) -> None:
    send = getattr(Catalog, method_name)

    def guarded(self: Catalog, *args, **kwargs) -> httpx.Response:  # noqa: ANN002, ANN003
        if not self.advertises(operation):
            pytest.skip(f"not advertised in config endpoints: {operation}")
        return send(self, *args, **kwargs)

    guarded.__name__ = send.__name__
    guarded.__doc__ = send.__doc__
    setattr(Catalog, method_name, guarded)


for _name, _operation in OPERATION_OF.items():
    assert _operation in ALL_OPERATIONS, _operation
    _advertised_only(_name, _operation)


def view_version(version_id: int, ns: list[str], sql: str) -> dict:
    return {
        "version-id": version_id,
        "timestamp-ms": int(time.time() * 1000),
        "schema-id": 0,
        "summary": {"engine-name": "krishiv-conformance"},
        "representations": [{"type": "sql", "sql": sql, "dialect": "spark"}],
        "default-namespace": ns,
    }


def error_type(r: httpx.Response) -> str:
    """The `error.type` of an ErrorModel body, or '' when the body is not one."""
    try:
        return r.json().get("error", {}).get("type", "")
    except ValueError:
        return ""


def error_message(r: httpx.Response) -> str:
    """The `error.message` of an ErrorModel body, or '' when the body is not one."""
    try:
        return r.json().get("error", {}).get("message", "")
    except ValueError:
        return ""


# Our catalog has one namespace level and refuses a nested one with this message
# (krishiv-platform-catalog `iceberg::error::IcebergError::NestedNamespace`).
NESTED_NAMESPACE_REFUSAL = "namespaces have one level here"


def nested_namespace_refused(r: httpx.Response) -> bool:
    """Only the catalog's own nested-namespace refusal; any other 400 (a malformed body included) is a failure."""
    return (r.status_code == 400 and error_type(r) == "BadRequestException"
            and NESTED_NAMESPACE_REFUSAL in error_message(r))


def register_refused_in_managed(r: httpx.Response) -> bool:
    """Only the catalog's refusal to register into a managed catalog (catalog section "register": a managed catalog's history
    is made by checked commits only, `KRISHIV_REGISTER_NOT_ALLOWED`); any other refusal is a failure."""
    try:
        body = r.json().get("error", {})
    except ValueError:
        return False
    return (r.status_code == 400 and body.get("type") == "BadRequestException"
            and body.get("krishiv_error_class") == "KRISHIV_REGISTER_NOT_ALLOWED")
