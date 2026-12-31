// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, expect, it, vi } from "vitest";
import { api, ApiError } from "#lib/api/client.ts";
import { createNamed } from "./edit-queries.ts";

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
