// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { type Operation, sampleInstallState } from "./sample";

describe("sampleInstallState", () => {
  const op = (state: string) => ({ id: "op_1", state }) as Operation;
  const started = { isPending: false, error: null, data: op("running") };

  it("follows the install's operation", () => {
    const at = (state: string) => sampleInstallState(started, { isError: false, data: op(state) });
    expect(sampleInstallState(started, { isError: false })).toBe("installing");
    expect([at("running"), at("succeeded"), at("failed"), at("cancelled")]).toEqual([
      "installing",
      "installed",
      "failed",
      "failed",
    ]);
  });

  it("is unknown, not failed, when the operation cannot be read; an end read before stays the end", () => {
    expect(sampleInstallState(started, { isError: true })).toBe("unknown");
    expect(sampleInstallState(started, { isError: true, data: op("running") })).toBe("unknown");
    expect(sampleInstallState(started, { isError: true, data: op("failed") })).toBe("failed");
  });
});
