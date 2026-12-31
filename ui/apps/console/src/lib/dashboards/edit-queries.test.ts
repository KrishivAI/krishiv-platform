// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { createNamed, type Try } from "./edit-queries.ts";

afterEach(() => vi.restoreAllMocks());

it("keeps every name it tries within the server's 64 characters", async () => {
  const names: string[] = [];
  vi.spyOn(api, "POST").mockImplementation(((_: string, { body }: { body: { name: string } }) => {
    names.push(body.name);
    const taken = { code: "already_exists", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "taken" };
    return Promise.reject(new ApiError(409, taken as never));
  }) as never);
  await expect(createNamed("acme", "Revenue ".repeat(12), new Map())).rejects.toBeInstanceOf(ApiError);
  expect(names).toHaveLength(8);
  expect(new Set(names).size).toBe(8);
  for (const name of names) expect(name).toMatch(/^[a-z][a-z0-9_]{0,63}$/);
  expect(names.at(-1)).toMatch(/[a-z]_[0-9a-f]{8}$/);
});

it("asks again for the try that had no answer, not for the names before it", async () => {
  const taken = () =>
    new ApiError(409, { code: "already_exists", class: "KRISHIV_OBJECT_NAME_TAKEN", message: "taken" } as never);
  const sent: { name: string; key: string }[] = [];
  const answers: (() => Promise<unknown>)[] = [
    () => Promise.reject(taken()),
    () => Promise.reject(new TypeError("no answer")),
    () => Promise.reject(new TypeError("no answer")),
    () => Promise.resolve({ data: { id: "dsh_2" }, response: new Response() }),
  ];
  vi.spyOn(api, "POST").mockImplementation(((
    _: string,
    init: { body: { name: string }; headers: Record<string, string> },
  ) => {
    sent.push({ name: init.body.name, key: init.headers["Idempotency-Key"] ?? "" });
    return answers[sent.length - 1]?.();
  }) as never);
  const held = new Map<string, Try>();
  await expect(createNamed("acme", "Sales", held)).rejects.toThrow("no answer");
  await expect(createNamed("acme", "Stock", held)).rejects.toThrow("no answer");
  expect(held.size).toBe(2);
  await expect(createNamed("acme", "Sales", held)).resolves.toMatchObject({ id: "dsh_2" });
  expect(sent.map((s) => s.name)).toEqual(["sales", "sales_2", "stock", "sales_2"]);
  expect(sent[3]?.key).toBe(sent[1]?.key);
  expect(sent[1]?.key).not.toBe(sent[0]?.key);
  // The other title still waits for its own answer.
  expect([...held.keys()]).toEqual([JSON.stringify(["acme", "Stock", null])]);
});
