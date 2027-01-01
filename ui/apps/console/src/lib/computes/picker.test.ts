// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { pickCompute } from "./picker.ts";

const c = (name: string, state: "running" | "stopped" = "stopped") => ({ id: `id-${name}`, name, state });

describe("pickCompute", () => {
  it("keeps the stored choice while it is usable", () => {
    expect(pickCompute([c("default"), c("etl")], "etl", null)?.name).toBe("etl");
  });
  it("falls back to default when the stored one is gone", () => {
    expect(pickCompute([c("adhoc", "running"), c("default")], "etl", null)?.name).toBe("default");
  });
  it("takes the first running one without a default", () => {
    expect(pickCompute([c("a"), c("b", "running")], null, null)?.name).toBe("b");
  });
  it("takes the first when none runs", () => {
    expect(pickCompute([c("a"), c("b")], null, null)?.name).toBe("a");
  });
  it("takes the workspace's default compute, by id, when nothing is stored", () => {
    expect(pickCompute([c("default"), c("etl"), c("bi", "running")], null, "id-etl")?.name).toBe("etl");
  });
  it("keeps a person's own choice over the workspace's default", () => {
    expect(pickCompute([c("default"), c("etl"), c("bi")], "bi", "id-etl")?.name).toBe("bi");
  });
  it("goes on without the workspace's default when that compute is not usable", () => {
    expect(pickCompute([c("default"), c("etl")], null, "id-gone")?.name).toBe("default");
  });
  it("waits for the workspace's default while it loads, unless the stored choice is usable", () => {
    expect(pickCompute([c("default", "running"), c("etl")], null, undefined)).toBeNull();
    expect(pickCompute([c("default"), c("etl")], "gone", undefined)).toBeNull();
    expect(pickCompute([c("default"), c("etl")], "etl", undefined)?.name).toBe("etl");
  });
  it("takes the only usable compute at once, whatever was stored and while the default loads", () => {
    expect(pickCompute([c("etl")], "gone", undefined)?.name).toBe("etl");
    expect(pickCompute([c("etl")], null, "id-gone")?.name).toBe("etl");
  });
  it("is null with no usable compute", () => {
    expect(pickCompute([], "etl", null)).toBeNull();
  });
});
