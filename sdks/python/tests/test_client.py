# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Krishiv AI
import json
import threading
import time
import unittest
import warnings
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from krishiv_platform import (
    ApiDeprecationWarning,
    ApiError,
    Client,
    OperationFailed,
    PipelineUpdateFailed,
    models,
)


class _Server(ThreadingHTTPServer):
    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _Handler)
        self.answers: list[tuple[int, dict, object]] = []
        self.seen: list[tuple[str, str, dict, bytes]] = []
        self.delay = 0.0


class _Handler(BaseHTTPRequestHandler):
    def _answer(self) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        self.server.seen.append((self.command, self.path, dict(self.headers), self.rfile.read(length)))
        status, headers, body = self.server.answers.pop(0)
        time.sleep(self.server.delay)
        data = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = do_PATCH = do_DELETE = _answer

    def log_message(self, *args: object) -> None:
        pass


class ClientTests(unittest.TestCase):
    def setUp(self) -> None:
        self.server = _Server()
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.client = Client(f"http://127.0.0.1:{self.server.server_port}/", "secret-token")

    def test_a_post_carries_the_token_and_a_repeat_key(self) -> None:
        self.server.answers = [(201, {"ETag": '"1"'}, {"id": "c"})]
        answer = self.client.request("create_compute", path={"ws": "a b/c"}, body={"name": "x"})
        method, path, headers, body = self.server.seen[0]
        self.assertEqual((method, path), ("POST", "/api/v1/w/a%20b%2Fc/computes"))
        self.assertEqual(headers["Authorization"], "Bearer secret-token")
        self.assertTrue(headers["Idempotency-Key"])
        self.assertEqual(json.loads(body), {"name": "x"})
        self.assertEqual((answer.status, answer.etag), (201, '"1"'))

    def test_an_action_keeps_its_suffix(self) -> None:
        self.server.answers = [(202, {}, {})]
        self.client.request("start_compute", path={"ws": "w", "compute": "c"})
        self.assertEqual(self.server.seen[0][1], "/api/v1/w/w/computes/c:start")

    def test_a_dot_segment_is_refused_before_anything_is_sent(self) -> None:
        with self.assertRaises(ValueError):
            self.client.request("list_computes", path={"ws": ".."})
        self.assertEqual(self.server.seen, [])

    def test_a_list_is_read_to_its_last_page(self) -> None:
        self.server.answers = [
            (200, {}, {"items": [1, 2], "next_page_token": "t"}),
            (200, {}, {"items": [3]}),
        ]
        self.assertEqual(list(self.client.paginate("list_computes", path={"ws": "w"})), [1, 2, 3])
        self.assertEqual(self.server.seen[1][1], "/api/v1/w/w/computes?page_token=t")

    def test_a_deprecated_operation_is_warned_of_once_on_an_error_too(self) -> None:
        headers = {"Deprecation": "@1797552000", "Sunset": "Fri, 31 Dec 2027 23:59:59 GMT"}
        error = {"error": {"code": "not_found", "message": "gone"}}
        self.server.answers = [(410, headers, error), (200, headers, {})]
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter("always")
            with self.assertRaises(ApiError):
                self.client.request("get_me")
            self.client.request("get_me")
        self.assertEqual(
            [(w.category, str(w.message)) for w in seen],
            [(ApiDeprecationWarning, "get_me is deprecated and stops working after Fri, 31 Dec 2027 23:59:59 GMT")],
        )

    def test_an_error_keeps_its_fields(self) -> None:
        error = {"code": "rate_limited", "message": "slow down", "support_id": "s1"}
        self.server.answers = [(429, {"Retry-After": "7"}, {"error": error})]
        with self.assertRaises(ApiError) as raised:
            self.client.request("get_me")
        self.assertEqual(
            (
                raised.exception.status,
                raised.exception.code,
                raised.exception.support_id,
                raised.exception.retry_after,
            ),
            (429, "rate_limited", "s1", 7),
        )

    def test_a_redirect_is_not_followed(self) -> None:
        self.server.answers = [(302, {"Location": "/elsewhere"}, None)]
        with self.assertRaises(ApiError):
            self.client.request("get_me")
        self.assertEqual(len(self.server.seen), 1)

    def test_long_work_that_fails_raises(self) -> None:
        self.server.answers = [(200, {}, {"id": "o", "state": "failed", "error": None})]
        with self.assertRaises(OperationFailed):
            self.client.wait({"id": "o", "state": "running"})
        self.assertTrue(self.server.seen[0][1].startswith("/api/v1/org/operations/o?wait_seconds="))

    def test_a_wait_outlasts_a_short_client_timeout(self) -> None:
        self.server.delay = 1.5
        self.server.answers = [(200, {}, {"id": "o", "state": "succeeded"})]
        client = Client(f"http://127.0.0.1:{self.server.server_port}/", "t", timeout=1)
        self.assertEqual(client.wait({"id": "o", "state": "running"})["state"], "succeeded")

    def test_a_pipeline_update_is_read_until_it_completes(self) -> None:
        self.server.answers = [
            (200, {}, {"id": "u", "state": "resolving"}),
            (200, {}, {"id": "u", "state": "completed"}),
        ]
        done = self.client.wait_for_pipeline_update(
            {"id": "u", "state": "queued"}, workspace="w", pipeline="p", poll_seconds=0
        )
        self.assertEqual(done["state"], "completed")
        self.assertEqual([seen[1] for seen in self.server.seen], ["/api/v1/w/w/pipelines/p/updates/u"] * 2)

    def test_a_cancelled_pipeline_update_raises(self) -> None:
        with self.assertRaises(PipelineUpdateFailed):
            self.client.wait_for_pipeline_update({"id": "u", "state": "cancelled"}, workspace="w", pipeline="p")
        self.assertEqual(self.server.seen, [])

    def test_a_wait_for_a_pipeline_update_gives_up(self) -> None:
        with self.assertRaises(TimeoutError):
            self.client.wait_for_pipeline_update(
                {"id": "u", "state": "running"}, workspace="w", pipeline="p", timeout=0
            )

    def test_a_patch_is_sent_as_the_document_says(self) -> None:
        self.server.answers = [(200, {}, {})]
        self.client.request("update_workspace", path={"ws": "w"}, body={})
        self.assertEqual(self.server.seen[0][2]["Content-Type"], "application/json")

    def test_the_models_are_public(self) -> None:
        self.assertIn("Operation", models.__all__)


if __name__ == "__main__":
    unittest.main()
