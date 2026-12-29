# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Krishiv AI
"""The client, written by hand over the generated models: the token, errors, repeat keys and paging."""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
import uuid
import warnings
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from email.message import Message
from typing import Any
from urllib.parse import quote, urlencode

from ._generated import OPERATIONS, Operation, PipelineRun

_FINISHED = ("succeeded", "failed", "cancelled")
_UPDATE_FINISHED = ("completed", "failed", "cancelled")
# The longest one `GET` of an operation may wait on the server.
_WAIT_SECONDS = 30


@dataclass(frozen=True)
class Response:
    """A successful answer."""

    status: int
    body: Any
    etag: str | None
    """Send it back as ``if_match`` to change this resource only if nobody else has."""


class ApiError(Exception):
    """An answer with an error status, in the API's one error shape."""

    def __init__(self, status: int, error: Mapping[str, Any], retry_after: int | None) -> None:
        self.status = status
        self.code: str | None = error.get("code")
        self.error_class: str | None = error.get("class")
        self.sqlstate: str | None = error.get("sqlstate")
        self.message: str = error.get("message") or f"HTTP {status}"
        self.hint: str | None = error.get("hint")
        self.details: Any = error.get("details")
        self.support_id: str | None = error.get("support_id")
        """Quote it when asking for help."""
        self.retry_after = retry_after
        """The seconds to wait, when the answer carried ``Retry-After``."""
        super().__init__(f"{status} {self.code}: {self.message}")


class OperationFailed(Exception):
    """Long work that ended as ``failed`` or ``cancelled``."""

    def __init__(self, operation: Operation) -> None:
        self.operation = operation
        super().__init__(f"operation {operation['id']} {operation['state']}: {operation.get('error')}")


class PipelineUpdateFailed(Exception):
    """A pipeline update that ended as ``failed`` or ``cancelled``."""

    def __init__(self, update: PipelineRun) -> None:
        self.update = update
        super().__init__(f"pipeline update {update['id']} {update['state']}: {update.get('error_message')}")


class ApiDeprecationWarning(FutureWarning):
    """The server marked the called operation as deprecated. A ``FutureWarning``, so it is shown by default."""


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    # Following a redirect would send the token to wherever it points.
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None


class Client:
    """Calls the API of one installation with one token."""

    def __init__(self, base_url: str, token: str, *, timeout: float = 60.0) -> None:
        if not base_url.startswith(("https://", "http://")):
            raise ValueError("base_url must start with https:// or http://")
        self._base = base_url.rstrip("/")
        self._token = token
        self._timeout = timeout
        self._opener = urllib.request.build_opener(_NoRedirect)
        self._warned: set[str] = set()

    def request(
        self,
        operation_id: str,
        *,
        path: Mapping[str, str] | None = None,
        query: Mapping[str, str | int | None] | None = None,
        body: Any = None,
        if_match: str | None = None,
        idempotency_key: str | None = None,
        timeout: float | None = None,
    ) -> Response:
        """Calls one operation of ``OPERATIONS``.

        Every ``POST`` carries an ``Idempotency-Key``: pass your own to make a retry of yours safe too.
        ``timeout`` replaces the client's socket timeout for this call.

        Raises:
            ApiError: the server answered with an error status.
        """
        method, template = OPERATIONS[operation_id]
        url = self._base + _fill(template, path or {})
        given = {k: v for k, v in (query or {}).items() if v is not None}
        if given:
            url += "?" + urlencode(given)
        headers = {"Authorization": f"Bearer {self._token}", "Accept": "application/json"}
        data = None
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if method == "POST":
            headers["Idempotency-Key"] = idempotency_key or str(uuid.uuid4())
        if if_match is not None:
            headers["If-Match"] = if_match
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self._opener.open(request, timeout=self._timeout if timeout is None else timeout) as answer:
                self._warn_if_deprecated(operation_id, answer.headers)
                return Response(answer.status, _decode(answer.read()), answer.headers.get("ETag"))
        except urllib.error.HTTPError as failure:
            with failure:
                self._warn_if_deprecated(operation_id, failure.headers)
                raise _api_error(failure) from None

    def _warn_if_deprecated(self, operation_id: str, headers: Message) -> None:
        """Warns once for each deprecated operation this client calls."""
        if headers.get("Deprecation") is None or operation_id in self._warned:
            return
        self._warned.add(operation_id)
        sunset = headers.get("Sunset")
        end = f" and stops working after {sunset}" if sunset else ""
        warnings.warn(f"{operation_id} is deprecated{end}", ApiDeprecationWarning, stacklevel=3)

    def paginate(
        self,
        operation_id: str,
        *,
        path: Mapping[str, str] | None = None,
        query: Mapping[str, str | int | None] | None = None,
    ) -> Iterator[Any]:
        """Every item of a list, page after page."""
        token: str | None = None
        while True:
            page = self.request(operation_id, path=path, query={**(query or {}), "page_token": token}).body
            yield from page["items"]
            token = page.get("next_page_token")
            if not token:
                return

    def wait(self, operation: Operation, *, workspace: str | None = None, timeout: float = 600.0) -> Operation:
        """Waits for long work to end. ``workspace`` is the one the operation was started in; leave it out
        for an operation of the organization, such as making a workspace.

        Raises:
            OperationFailed: it ended as ``failed`` or ``cancelled``.
            TimeoutError: it did not end within ``timeout`` seconds.
        """
        operation_id = "get_org_operation" if workspace is None else "get_operation"
        path = {"op": operation["id"]} | ({} if workspace is None else {"ws": workspace})
        deadline = time.monotonic() + timeout
        while operation["state"] not in _FINISHED:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"operation {operation['id']} is still {operation['state']}")
            asked = time.monotonic()
            wait_seconds = min(_WAIT_SECONDS, int(left))
            # The server holds the answer for up to ``wait_seconds``: the socket waits that much longer.
            operation = self.request(
                operation_id,
                path=path,
                query={"wait_seconds": wait_seconds},
                timeout=self._timeout + wait_seconds,
            ).body
            # A server that answers at once must not be asked in a tight loop.
            if operation["state"] not in _FINISHED and time.monotonic() - asked < 1:
                time.sleep(min(1.0, max(0.0, deadline - time.monotonic())))
        if operation["state"] != "succeeded":
            raise OperationFailed(operation)
        return operation

    def wait_for_pipeline_update(
        self,
        update: PipelineRun,
        *,
        workspace: str,
        pipeline: str,
        timeout: float = 3600.0,
        poll_seconds: float = 2.0,
    ) -> PipelineRun:
        """Waits for a pipeline update to end, such as the answer of ``run_pipeline``. ``workspace`` and
        ``pipeline`` are the ids the update was started with.

        Raises:
            PipelineUpdateFailed: it ended as ``failed`` or ``cancelled``.
            TimeoutError: it did not end within ``timeout`` seconds. The update itself goes on.
        """
        path = {"ws": workspace, "pipeline": pipeline, "update": update["id"]}
        deadline = time.monotonic() + timeout
        while update["state"] not in _UPDATE_FINISHED:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"pipeline update {update['id']} is still {update['state']}")
            time.sleep(min(poll_seconds, left))
            update = self.request("get_pipeline_update", path=path).body
        if update["state"] != "completed":
            raise PipelineUpdateFailed(update)
        return update


def _fill(template: str, values: Mapping[str, str]) -> str:
    segments = []
    used = set()
    for segment in template.split("/"):
        if segment.startswith("{"):
            name, _, action = segment[1:].partition("}")
            value = values[name]
            if value in ("", ".", ".."):
                raise ValueError(f"path value {name}={value!r} is not a name")
            used.add(name)
            segment = quote(value, safe="") + action
        segments.append(segment)
    if unknown := set(values) - used:
        raise ValueError(f"no such path value: {', '.join(sorted(unknown))}")
    return "/".join(segments)


def _decode(data: bytes) -> Any:
    return json.loads(data) if data else None


def _api_error(failure: urllib.error.HTTPError) -> ApiError:
    try:
        error = json.loads(failure.read())["error"]
    except (ValueError, KeyError, TypeError):
        error = {}
    after = failure.headers.get("Retry-After")
    return ApiError(failure.code, error, int(after) if after and after.isdigit() else None)
