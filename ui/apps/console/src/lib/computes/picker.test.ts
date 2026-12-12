// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { pickCompute } from "./picker.ts";

const c = (name: string, state: "running" | "stopped" = "stopped") => ({ name, state });

describe("pickCompute", () => {
  it("keeps the stored choice while it is usable", () => {
    expect(pickCompute([c("default"), c("etl")], "etl")?.name).toBe("etl");
  });
  it("falls back to default when the stored one is gone", () => {
    expect(pickCompute([c("adhoc", "running"), c("default")], "etl")?.name).toBe("default");
  });
  it("takes the first running one without a default", () => {
    expect(pickCompute([c("a"), c("b", "running")], null)?.name).toBe("b");
  });
  it("takes the first when none runs", () => {
    expect(pickCompute([c("a"), c("b")], null)?.name).toBe("a");
  });
  it("is null with no usable compute", () => {
    expect(pickCompute([], "etl")).toBeNull();
  });
});
