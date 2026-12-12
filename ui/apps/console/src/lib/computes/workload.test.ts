// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { atLimit, depths, isClamped, orMore, ownName, policyText, usedOf, type ResourceGroup } from "./workload";

const g = (group_id: string, parent_id: string, more: Partial<ResourceGroup> = {}): ResourceGroup => ({
  group_id,
  parent_id,
  state: "active",
  scheduling_policy: "weighted_fair",
  scheduling_weight: 1,
  priority: 0,
  workload_class: "batch",
  hard_concurrency_limit: 4,
  max_queued: 10,
  ...more,
});

describe("Workload rows (ListResourceGroups)", () => {
  it("indents a group under its parent and survives a cycle", () => {
    const rows = [g("root", ""), g("root.etl", "root"), g("root.etl.nightly", "root.etl"), g("adhoc", "")];
    expect([...depths(rows)]).toEqual([
      ["root", 0],
      ["root.etl", 1],
      ["root.etl.nightly", 2],
      ["adhoc", 0],
    ]);
    const cycle = [g("a", "b"), g("b", "a")];
    expect(depths(cycle).get("a")).toBe(2);
  });
  it("names a group without its parent's path", () => {
    expect(ownName(g("root.etl.nightly", "root.etl"))).toBe("nightly");
    expect(ownName(g("root", ""))).toBe("root");
    expect(ownName(g("other", "root"))).toBe("other");
  });
  it("says the scheduling policy with its weight or priority", () => {
    expect(policyText(g("r", "", { scheduling_weight: 3 }))).toBe("Fair, weight 3");
    expect(policyText(g("r", "", { scheduling_policy: "query_priority", priority: 5 }))).toBe("By priority, 5");
  });
  it("shows use and limit, the use alone without one, a dash when hidden", () => {
    const n = (x: number) => String(x);
    expect(usedOf(3, 8, n)).toBe("3 / 8");
    expect(usedOf(3, null, n)).toBe("3");
    expect(usedOf(null, 8, n)).toBe("—");
  });
  it("marks a count at its limit; a queue of 0 is full at 0", () => {
    expect(atLimit(4, 4)).toBe(true);
    expect(atLimit(3, 4)).toBe(false);
    expect(atLimit(null, 4)).toBe(false);
    expect(atLimit(0, 0, true)).toBe(true);
    expect(atLimit(0, 0)).toBe(false);
  });
});

describe("clamped values (sent as 9007199254740991)", () => {
  it("names the fields platformd clamped", () => {
    const c = g("a", "", { clamped: ["scan_quota_bytes"] });
    expect(isClamped(c, "scan_quota_bytes")).toBe(true);
    expect(isClamped(c, "max_queued")).toBe(false);
    expect(isClamped(g("b", ""), "scan_quota_bytes")).toBe(false);
  });
  it("writes a clamped value as at least that much", () => {
    expect(orMore("8 PiB", true)).toBe("8 PiB or more");
    expect(orMore("8 PiB", false)).toBe("8 PiB");
    expect(usedOf(1, 2, String, [false, true])).toBe(usedOf(1, 2, String).replace("2", "2 or more"));
  });
});
