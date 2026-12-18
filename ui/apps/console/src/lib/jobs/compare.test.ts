// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { factsOf, farApart, taskChanged, taskDiffers, type ComparedAttempt, type Comparison } from "./compare.ts";

const attempt = (extra: Partial<ComparedAttempt> = {}): ComparedAttempt => ({
  task_kind: "sql",
  state: "succeeded",
  repair_pass: 0,
  attempt: 1,
  replayed: false,
  duration_ms: 44_000,
  bytes_scanned: 1_000,
  rows_read: 100,
  rows_written: 10,
  ...extra,
});
const run = (id: string, extra: Partial<Comparison["a"]> = {}): Comparison["a"] => ({
  id,
  job_id: "job_1",
  job_name: "nightly",
  job_version: 6,
  parameters: {},
  queued_at: "2026-11-27T02:00:00Z",
  repair_pass: 0,
  state: "succeeded",
  trigger_kind: "cron",
  ...extra,
});
const comparison = (extra: Partial<Comparison> = {}): Comparison => ({
  a: run("run_1"),
  b: run("run_2"),
  parameters: [],
  definition: [],
  tasks: [{ task_key: "load", a: attempt(), b: attempt() }],
  ...extra,
});

describe("what counts as a difference", () => {
  test("a tenth apart, and a figure that is not known is none", () => {
    expect(farApart(100, 90)).toBe(false);
    expect(farApart(100, 89)).toBe(true);
    expect(farApart(0, 1)).toBe(true);
    expect(farApart(0, 0)).toBe(false);
    expect(farApart(null, 5)).toBe(false);
  });
  test("a task: outcome, time, rows, bytes, or one run only", () => {
    const differs = (b: ComparedAttempt | null) => taskDiffers({ task_key: "load", a: attempt(), b }, []);
    expect(differs(attempt())).toBe(false);
    expect(differs(attempt({ attempt: 2 }))).toBe(false);
    expect(differs(attempt({ state: "failed" }))).toBe(true);
    expect(differs(attempt({ duration_ms: 60_000 }))).toBe(true);
    expect(differs(attempt({ rows_written: 0 }))).toBe(true);
    expect(differs(attempt({ rows_read: 200 }))).toBe(true);
    expect(differs(attempt({ bytes_scanned: 2_000 }))).toBe(true);
    expect(differs(attempt({ duration_ms: null, rows_written: null }))).toBe(false);
    expect(differs(null)).toBe(true);
  });
  test("times less than a second apart are the same", () => {
    const of = (duration_ms: number) => attempt({ duration_ms });
    expect(taskDiffers({ task_key: "load", a: of(20), b: of(400) }, [])).toBe(false);
  });
  test("a changed definition is the task's own, not that of a task whose name starts the same", () => {
    const definition = [{ field: "tasks.load_all.statements", a: ["x"], b: ["y"] }];
    expect(taskChanged(definition, "load_all")).toBe(true);
    expect(taskChanged(definition, "load")).toBe(false);
    expect(taskChanged([{ field: "tasks.load", b: {} }], "load")).toBe(true);
    expect(taskChanged(null, "load")).toBeUndefined();
  });
  test("the facts of a pair", () => {
    expect(factsOf(comparison())).toEqual({
      job: false,
      outcome: false,
      version: false,
      definition: false,
      parameters: false,
      tasks: 0,
    });
    const c = comparison({
      b: run("run_2", { state: "failed", job_version: 7 }),
      definition: [{ field: "tasks.load.statements", a: ["x"], b: ["y"] }],
      parameters: [{ field: "day", a: "1", b: "2" }],
    });
    expect(factsOf(c)).toEqual({
      job: false,
      outcome: true,
      version: true,
      definition: true,
      parameters: true,
      tasks: 1,
    });
  });
  test("of two jobs, the version numbers say nothing; a deleted job's definition is not known", () => {
    const f = factsOf(comparison({ b: run("run_2", { job_id: "job_2", job_version: 1 }), definition: null }));
    expect(f).toMatchObject({ job: true, version: undefined, definition: undefined });
    const gone = { job_version: null };
    const deleted = factsOf(comparison({ a: run("run_1", gone), b: run("run_2", gone), definition: null }));
    expect(deleted.version).toBeUndefined();
  });
});
