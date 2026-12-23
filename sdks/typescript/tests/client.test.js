// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
import assert from "node:assert/strict";
import { test } from "node:test";
import { ApiError, createKrishivClient, paginate } from "../dist/index.js";

function client(answer, seen = []) {
  return createKrishivClient({
    baseUrl: "http://127.0.0.1:1/",
    token: "secret-token",
    fetch: async (request) => {
      seen.push(request);
      return answer;
    },
  });
}

test("a post carries the token and a repeat key", async () => {
  const seen = [];
  const answer = new Response('{"id":"o"}', { status: 202, headers: { "Content-Type": "application/json" } });
  await client(answer, seen).POST("/api/v1/org/workspaces", { body: { name: "x" } });
  assert.equal(seen[0].headers.get("Authorization"), "Bearer secret-token");
  assert.ok(seen[0].headers.get("Idempotency-Key"));
  assert.equal(seen[0].url, "http://127.0.0.1:1/api/v1/org/workspaces");
});

test("slashes at the end of the base address are dropped, others stay", async () => {
  for (const [baseUrl, want] of [
    ["http://127.0.0.1:1", "http://127.0.0.1:1/api/v1/me"],
    ["http://127.0.0.1:1///", "http://127.0.0.1:1/api/v1/me"],
    ["http://127.0.0.1:1/a//b/", "http://127.0.0.1:1/a//b/api/v1/me"],
  ]) {
    let url;
    const krishiv = createKrishivClient({
      baseUrl,
      token: "secret-token",
      fetch: async (request) => {
        url = request.url;
        return new Response("{}", { status: 200, headers: { "Content-Type": "application/json" } });
      },
    });
    await krishiv.GET("/api/v1/me");
    assert.equal(url, want);
  }
});

test("an error status throws with its fields", async () => {
  const error = { error: { code: "rate_limited", message: "slow down", support_id: "s1" } };
  const answer = new Response(JSON.stringify(error), { status: 429, headers: { "Retry-After": "7" } });
  await assert.rejects(
    client(answer).GET("/api/v1/me"),
    (e) => e instanceof ApiError && e.code === "rate_limited" && e.supportId === "s1" && e.retryAfterSeconds === 7,
  );
});

test("a list is read to its last page", async () => {
  const pages = { first: { items: [1, 2], next_page_token: "t" }, t: { items: [3] } };
  const items = [];
  for await (const item of paginate(async (token) => pages[token ?? "first"])) items.push(item);
  assert.deepEqual(items, [1, 2, 3]);
});

test("a deprecated operation is warned of once, on an error too", async (t) => {
  const warn = t.mock.method(console, "warn", () => {});
  let status = 200;
  const krishiv = createKrishivClient({
    baseUrl: "http://127.0.0.1:1/",
    token: "secret-token",
    fetch: async () =>
      new Response("{}", { status, headers: { Deprecation: "@1797552000", Sunset: "Fri, 31 Dec 2027 23:59:59 GMT" } }),
  });
  await krishiv.GET("/api/v1/me");
  status = 410;
  await assert.rejects(krishiv.GET("/api/v1/me"), ApiError);
  assert.deepEqual(
    warn.mock.calls.map((c) => c.arguments[0]),
    ["krishiv: GET /api/v1/me is deprecated and stops working after Fri, 31 Dec 2027 23:59:59 GMT"],
  );
});
