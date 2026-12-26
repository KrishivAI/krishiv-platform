// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { type Operation, operationQuery, sampleInstallState } from "./sample";

describe("sampleInstallState", () => {
  const op = (state: string) => ({ id: "op_1", state }) as Operation;
  const absent = { isPending: false, data: false };
  const started = { isPending: false, error: null, data: op("running") };

  it("follows the install's operation", () => {
    const at = (state: string) => sampleInstallState(started, { isError: false, data: op(state) }, absent);
    expect(sampleInstallState(started, { isError: false }, absent)).toBe("installing");
    expect([at("running"), at("succeeded"), at("failed"), at("cancelled")]).toEqual([
      "installing",
      "installed",
      "failed",
      "failed",
    ]);
  });

  it("is unknown, not failed, when the operation cannot be read; an end read before stays the end", () => {
    expect(sampleInstallState(started, { isError: true }, absent)).toBe("unknown");
    expect(sampleInstallState(started, { isError: true, data: op("running") }, absent)).toBe("unknown");
    expect(sampleInstallState(started, { isError: true, data: op("failed") }, absent)).toBe("failed");
  });

  it("is unknown, and no longer asked about, once an operation ended in a state not known here", () => {
    const over = { ...op("expired"), finished_at: "2026-12-26T10:00:00Z" } as Operation;
    const every = (data: Operation) =>
      operationQuery("ws_1", data).refetchInterval({ state: { data, status: "success" } });
    expect(sampleInstallState(started, { isError: false, data: over }, absent)).toBe("unknown");
    expect(sampleInstallState(started, { isError: false, data: op("paused") }, absent)).toBe("installing");
    expect([every(over), every(op("succeeded")), every(op("paused"))]).toEqual([false, false, 2_000]);
  });

  it("is what the catalog says before an install is started, and the install's own result after", () => {
    const none = { isPending: false, error: null };
    const off = { isError: false };
    const at = (loaded: { isPending: boolean; data?: boolean }) => sampleInstallState(none, off, loaded);
    expect(at({ isPending: true })).toBe("checking");
    expect(at({ isPending: false, data: true })).toBe("present");
    expect(at(absent)).toBe("absent");
    // The look failed: the install is offered, and the server says so if the data is there.
    expect(at({ isPending: false })).toBe("absent");
    const there = { isPending: false, data: true };
    expect(sampleInstallState(started, { isError: false, data: op("succeeded") }, there)).toBe("installed");
    expect(sampleInstallState(started, { isError: false, data: op("failed") }, there)).toBe("failed");
    expect(sampleInstallState({ isPending: true, error: null }, off, there)).toBe("installing");
  });
});
