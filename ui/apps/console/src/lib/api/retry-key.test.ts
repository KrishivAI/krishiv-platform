// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "./client.ts";
import { retryKey } from "./retry-key.ts";

describe("the key of a write that starts work", () => {
  const key = (k: ReturnType<typeof retryKey>, write: unknown) => k.headers(write)["Idempotency-Key"];

  it("stays for the next try while the outcome is unknown", () => {
    const k = retryKey();
    const first = key(k, { run: "r1" });
    k.settle(new TypeError("Failed to fetch"));
    expect(key(k, { run: "r1" })).toBe(first);
    k.settle(new ApiError(503, undefined));
    expect(key(k, { run: "r1" })).toBe(first);
  });

  it("changes with the write", () => {
    const k = retryKey();
    const first = key(k, { run: "r1", accept: false });
    k.settle(new TypeError("Failed to fetch"));
    expect(key(k, { run: "r1", accept: true })).not.toBe(first);
  });

  it("changes once the server answered", () => {
    const k = retryKey();
    const first = key(k, { run: "r1" });
    k.settle();
    const second = key(k, { run: "r1" });
    expect(second).not.toBe(first);
    k.settle(new ApiError(409, undefined));
    expect(key(k, { run: "r1" })).not.toBe(second);
  });
});
