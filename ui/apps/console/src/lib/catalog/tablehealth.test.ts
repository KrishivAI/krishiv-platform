// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { figures, isEmpty, noGradeCause, reasons, type HealthCheck, type TableHealth } from "./tablehealth.ts";

const KINDS = ["small_files", "many_files", "delete_files", "snapshots", "manifests", "orphan_files"] as const;
const health = (
  levels: Partial<Record<HealthCheck["check"], Partial<HealthCheck>>>,
  over: object = {},
): TableHealth => ({
  score: 100,
  grade: "A",
  snapshot_id: "7",
  committed_at: "2026-12-13T12:00:00Z",
  data_files: 12,
  delete_files: 0,
  total_bytes: 2048,
  snapshots: 3,
  manifests: null,
  checks: KINDS.map((check) => ({ check, level: "ok", cause: null, ...levels[check] })),
  ...over,
});

describe("reasons", () => {
  it("lists critical, then warning, then unknown, in the server's order within a level, and leaves out what is fine", () => {
    const h = health({
      small_files: { level: "warning" },
      many_files: { level: "unknown", cause: "not_recorded" },
      snapshots: { level: "warning" },
      manifests: { level: "critical" },
      orphan_files: { level: "unknown", cause: "not_measured" },
    });
    expect(reasons(h).map((r) => r.check)).toEqual([
      "manifests",
      "small_files",
      "snapshots",
      "many_files",
      "orphan_files",
    ]);
  });
  it("is empty when every check is fine", () => {
    expect(reasons(health({}))).toEqual([]);
  });
});

describe("figures", () => {
  it("gives a check's figures, zero included, and leaves out one that is not known", () => {
    const h = health({});
    expect(figures(h, "delete_files")).toEqual([
      { figure: "delete_files", value: 0 },
      { figure: "data_files", value: 12 },
    ]);
    expect(figures(h, "manifests")).toEqual([]);
    expect(figures(h, "orphan_files")).toEqual([]);
  });
});

describe("noGradeCause", () => {
  it("is the cause of the first check that could not be made", () => {
    expect(noGradeCause(health({ many_files: { level: "unknown", cause: "inconsistent" } }))).toBe("inconsistent");
  });
  it("counts the snapshots and the manifests too", () => {
    expect(noGradeCause(health({ snapshots: { level: "unknown", cause: "unreadable" } }))).toBe("unreadable");
  });
  it("leaves out a check that nothing measures yet", () => {
    expect(noGradeCause(health({ orphan_files: { level: "unknown", cause: "not_measured" } }))).toBeUndefined();
  });
});

describe("isEmpty", () => {
  it("needs a score: without one the snapshot is only not known", () => {
    expect(isEmpty(health({}, { snapshot_id: null }))).toBe(true);
    expect(isEmpty(health({}, { snapshot_id: null, score: null }))).toBe(false);
    expect(isEmpty(health({}))).toBe(false);
  });
});
