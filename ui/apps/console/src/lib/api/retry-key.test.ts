// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { retryKey } from "./retry-key.ts";

describe("the key of a write that starts work", () => {
  const key = (k: ReturnType<typeof retryKey>, write: unknown) => k.headers(write)["Idempotency-Key"];

  it("stays until the write is done, whatever the tries before were answered", () => {
    const k = retryKey();
    const first = key(k, { run: "r1" });
    expect(key(k, { run: "r1" })).toBe(first);
    k.done();
    expect(key(k, { run: "r1" })).not.toBe(first);
  });

  it("changes with the write", () => {
    const k = retryKey();
    const first = key(k, { run: "r1", accept: false });
    expect(key(k, { run: "r1", accept: true })).not.toBe(first);
  });
});
