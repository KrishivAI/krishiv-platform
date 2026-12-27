// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import {
  catalogNameOk,
  connectionBody,
  connectionProblems,
  nameTaken,
  needsCompute,
  schemaNames,
  testConnection,
  type ConnectionForm,
} from "./external.ts";

const GOOD: ConnectionForm = {
  name: " crm_pg ",
  host: "db.example.com",
  port: "5432",
  database: "app",
  user: "reader",
  secret: "main.app.crm_pw",
};

describe("the connection form", () => {
  it("accepts a whole form and sends it trimmed, the password as a secret's name", () => {
    expect(connectionProblems(GOOD)).toEqual([]);
    expect(connectionBody(GOOD)).toEqual({
      name: "crm_pg",
      kind: "postgres",
      options: { host: "db.example.com", port: 5432, database: "app", user: "reader" },
      secret_refs: { password: "main.app.crm_pw" },
    });
  });

  it("names each field that is missing, in the form's order", () => {
    const empty = { name: "", host: " ", port: "", database: "", user: "", secret: "" };
    expect(connectionProblems(empty)).toEqual(["name", "host", "port", "database", "user", "secret"]);
  });

  it.each(["postgres://u:pw@db.example.com/app", "u@db.example.com", "db.example.com:5432", "db example", "db?x=1"])(
    "refuses %s as a host: it may hold a password, or a port of its own",
    (host) => expect(connectionProblems({ ...GOOD, host })).toEqual(["host"]),
  );

  it.each(["10.0.0.4", "::1", "2001:db8::4"])("takes %s as a host", (host) =>
    expect(connectionProblems({ ...GOOD, host })).toEqual([]),
  );

  it.each(["0", "65536", "54x", "-1", "5432.5"])("refuses port %s", (port) =>
    expect(connectionProblems({ ...GOOD, port })).toEqual(["port"]),
  );
});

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
