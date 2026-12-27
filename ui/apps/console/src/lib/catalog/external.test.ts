// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { catalogNameOk, nameTaken, needsCompute, schemaNames, testConnection } from "./external.ts";

it("reads schema names between commas, each once, none empty", () => {
  expect(schemaNames(" public, sales,,public ,")).toEqual(["public", "sales"]);
  expect(schemaNames(" ")).toEqual([]);
});

it("leaves `__` names to the catalog", () => {
  expect(["crm", " crm "].map(catalogNameOk)).toEqual([true, true]);
  expect(["", " ", "__crm"].map(catalogNameOk)).toEqual([false, false, false]);
});

it("offers a compute only when the server says none answered", () => {
  const error = (status: number, code: string) =>
    new ApiError(status, { code, message: code, support_id: "s" } as never);
  expect(needsCompute(error(409, "not_ready"))).toBe(true);
  expect(needsCompute(error(409, "conflict"))).toBe(false);
  expect(needsCompute(new Error("not_ready"))).toBe(false);
});

it("says a name is taken only for that refusal", () => {
  const error = (status: number, code: string) =>
    new ApiError(status, { code, message: code, support_id: "s" } as never);
  expect(nameTaken(error(409, "conflict"))).toBe(true);
  expect(nameTaken(error(409, "not_ready"))).toBe(false);
  expect(nameTaken(error(400, "conflict"))).toBe(false);
  expect(nameTaken(null)).toBe(false);
});

describe("waiting for a test", () => {
  afterEach(() => vi.restoreAllMocks());
  const serve = (states: string[]) => {
    const asked: string[] = [];
    const answer = (method: string) => (path: string, init?: { signal?: AbortSignal }) => {
      init?.signal?.throwIfAborted();
      asked.push(`${method} ${path}`);
      const state = states[Math.min(asked.length, states.length) - 1];
      return Promise.resolve({ data: { id: "op_1", kind: "connection.test", state }, response: new Response() });
    };
    vi.spyOn(api, "POST").mockImplementation(answer("POST") as never);
    vi.spyOn(api, "GET").mockImplementation(answer("GET") as never);
    return asked;
  };

  it("asks for the operation until it has ended", async () => {
    const asked = serve(["pending", "running", "succeeded"]);
    const op = await testConnection("acme", "con_1", new AbortController().signal, 0);
    expect(op?.state).toBe("succeeded");
    expect(asked).toEqual([
      "POST /api/v1/w/{ws}/connections/{con}:test",
      "GET /api/v1/w/{ws}/operations/{op}",
      "GET /api/v1/w/{ws}/operations/{op}",
    ]);
  });

  it("gives up after the time a test has, without an answer", async () => {
    const asked = serve(["running"]);
    expect(await testConnection("acme", "con_1", new AbortController().signal, 0)).toBeUndefined();
    expect(asked).toHaveLength(7);
  });

  it("stops asking when the page is left", async () => {
    const asked = serve(["running"]);
    const leaving = new AbortController();
    leaving.abort();
    await expect(testConnection("acme", "con_1", leaving.signal, 0)).rejects.toThrow();
    expect(asked).toEqual([]);
  });
});
