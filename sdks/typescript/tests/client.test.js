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
