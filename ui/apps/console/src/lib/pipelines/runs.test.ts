// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

import { describe, expect, it } from "vitest";
import { againBody, firstFailed, going, ordered, skippedCount, workedMs } from "./runs.ts";
import type { DatasetRefresh, PipelineRun } from "./runs.ts";

const run = (over: Partial<PipelineRun> = {}): PipelineRun => ({
  id: "pu_1",
  state: "running",
  trigger: "manual",
  all_datasets: true,
  cancel_requested: false,
  continuous: false,
  datasets: [],
  error_message_withheld: false,
  full_refresh: [],
  include_downstream: false,
  queued_at: "2026-12-28T05:00:00Z",
  requested_by: { kind: "user", id: "u_1" } as PipelineRun["requested_by"],
  ...over,
});
const dataset = (name: string, state: string): DatasetRefresh => ({ name, state, reasons: [] });

describe("going", () => {
  it("ends with a final state or an end time", () => {
    expect(going(run())).toBe(true);
    expect(going(run({ state: "waiting" }))).toBe(true);
    for (const state of ["completed", "failed", "cancelled"]) expect(going(run({ state }))).toBe(false);
    expect(going(undefined)).toBe(false);
  });

  it("follows a state it does not know until the run has an end", () => {
    expect(going(run({ state: "draining" }))).toBe(true);
    expect(going(run({ state: "draining", ended_at: "2026-12-28T05:01:00Z" }))).toBe(false);
  });
});

describe("workedMs", () => {
  const started_at = "2026-12-28T05:00:10Z";
  const now = Date.parse("2026-12-28T05:01:10Z");

  it("counts from the start to the end, or to now", () => {
    expect(workedMs(run({ started_at }), now)).toBe(60_000);
    expect(workedMs(run({ state: "completed", started_at, ended_at: "2026-12-28T05:00:15Z" }), now)).toBe(5_000);
  });

  it("is nothing before the start and never negative", () => {
    expect(workedMs(run({ state: "queued" }), now)).toBeUndefined();
    expect(workedMs(run({ started_at }), Date.parse("2026-12-28T05:00:00Z"))).toBe(0);
  });

  it("does not keep counting for an ended run without an end time", () => {
    expect(workedMs(run({ state: "failed", started_at }), now)).toBeUndefined();
  });
});

describe("the datasets of a run", () => {
  const all = [
    dataset("a", "completed"),
    dataset("b", "queued"),
    dataset("c", "failed"),
    dataset("d", "skipped"),
    dataset("e", "running"),
    dataset("f", "failed"),
  ];

  it("puts running, failed and waiting ones first and keeps the order inside a group", () => {
    expect(ordered(all).map((d) => d.name)).toEqual(["e", "c", "f", "b", "a", "d"]);
    expect(all[0]?.name).toBe("a");
  });

  it("finds the first failed one and counts the skipped ones", () => {
    expect(firstFailed(all)?.name).toBe("c");
    expect(firstFailed([])).toBeUndefined();
    expect(skippedCount(all)).toBe(1);
  });
});

describe("againBody", () => {
  it("runs everything again after a run of everything", () => {
    expect(againBody(run({ datasets: ["a"], full_refresh: ["a"] }))).toEqual({});
  });

  it("repeats the chosen datasets without the full refresh", () => {
    const chosen = run({ all_datasets: false, datasets: ["a", "b"], full_refresh: ["a"], include_downstream: true });
    expect(againBody(chosen)).toEqual({ datasets: ["a", "b"], include_downstream: true });
  });

  it("offers nothing when none of the chosen datasets can be seen", () => {
    expect(againBody(run({ all_datasets: false }))).toBeUndefined();
  });
});
