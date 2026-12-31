// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { components } from "#lib/api/schema.gen.ts";
import { computeOption } from "./option.ts";

const size = (name: string, credits_per_hour: number | null) =>
  ({ name, credits_per_hour }) as components["schemas"]["ComputeSize"];

describe("computeOption", () => {
  it("says the size, the state and the price", () => {
    const sizes = [size("S", 1), size("M", 2)];
    expect(computeOption("nightly", { size: "M", state: "stopped" }, sizes)).toBe(
      "nightly, M, Stopped, 2 credits an hour",
    );
    expect(computeOption("bi", { size: "S", state: "running" }, sizes)).toBe("bi, S, Running, 1 credit an hour");
  });

  it("leaves the price out where there is none, and while the sizes are not read", () => {
    expect(computeOption("bi", { size: "S", state: "running" }, [size("S", null)])).toBe("bi, S, Running");
    expect(computeOption("bi", { size: "S", state: "running" }, undefined)).toBe("bi, S, Running");
  });

  it("is the name alone for a compute that is not in the list", () => {
    expect(computeOption("gone", undefined, [])).toBe("gone");
  });
});
