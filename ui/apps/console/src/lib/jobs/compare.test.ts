// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import {
  compareRuns,
  definitionDifferences,
  factsOf,
  farApart,
  sameVersion,
  taskChanged,
  taskDiffers,
  type ComparedAttempt,
  type Comparison,
  type Side,
} from "./compare.ts";
import type { Attempt } from "./model.ts";

const attempt = (extra: Partial<ComparedAttempt> = {}): ComparedAttempt => ({
  task_kind: "sql",
  state: "succeeded",
  repair_pass: 0,
  attempt: 1,
  duration_ms: 44_000,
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
  test("a task: outcome, time, or one run only", () => {
    const differs = (b: ComparedAttempt | null) => taskDiffers({ task_key: "load", a: attempt(), b }, []);
    expect(differs(attempt())).toBe(false);
    expect(differs(attempt({ attempt: 2 }))).toBe(false);
    expect(differs(attempt({ state: "failed" }))).toBe(true);
    expect(differs(attempt({ duration_ms: 60_000 }))).toBe(true);
    expect(differs(attempt({ duration_ms: null }))).toBe(false);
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

type Definition = NonNullable<Side["definition"]>;
const definition = (extra: Partial<Definition> = {}): Definition => ({
  tasks: [{ key: "load", kind: "sql", statements: ["SELECT 1"] }],
  ...extra,
});
const tried = (task_key: string, extra: Partial<Attempt> = {}): Attempt => ({
  id: `att_${task_key}`,
  task_key,
  task_kind: "sql",
  repair_pass: 0,
  attempt: 1,
  state: "succeeded",
  query_ids: [],
  started_at: "2026-11-27T02:00:00Z",
  ended_at: "2026-11-27T02:00:41Z",
  ...extra,
});
const side = (extra: Partial<Side> = {}): Side => ({
  run: run("run_1"),
  attempts: [tried("load")],
  definition: definition(),
  ...extra,
});

describe("two definitions", () => {
  test("the same whatever the order of their fields; a null field is one that is not set", () => {
    const a = definition({ compute: "auto", timeout_seconds: null, parameters: { x: "1", y: "2" } });
    const b = definition({ parameters: { y: "2", x: "1" }, compute: "auto" });
    expect(definitionDifferences(a, b)).toEqual([]);
  });
  test("each field that differs is named: the job's, a parameter's, a task's", () => {
    const a = definition({ compute: "auto", parameters: { day: "1", only: "a" } });
    const b = definition({
      compute: "shared:etl",
      parameters: { day: "2" },
      tasks: [{ key: "load", kind: "sql", statements: ["SELECT 2"] }],
    });
    expect(definitionDifferences(a, b)).toEqual([
      { field: "compute", a: "auto", b: "shared:etl" },
      { field: "parameters.day", a: "1", b: "2" },
      { field: "parameters.only", a: "a", b: undefined },
      { field: "tasks.load.statements", a: ["SELECT 1"], b: ["SELECT 2"] },
    ]);
  });
  test("a parameter of one side only that has the name of what every object has", () => {
    const a = definition({ parameters: {} });
    const b = definition({ parameters: { constructor: "1" } as unknown as Record<string, string> });
    expect(definitionDifferences(a, b)).toEqual([{ field: "parameters.constructor", a: undefined, b: "1" }]);
  });
  test("a task of one side only is one difference, and the order of the tasks is none", () => {
    const [load] = definition().tasks;
    const other = { key: "clean", kind: "sql", statements: ["SELECT 3"] } as Definition["tasks"][number];
    const both = definition({ tasks: [load!, other] });
    expect(definitionDifferences(definition(), both)).toEqual([{ field: "tasks.clean", a: undefined, b: other }]);
    expect(definitionDifferences(both, definition({ tasks: [other, load!] }))).toEqual([]);
  });
  test("the order of statements is a difference", () => {
    const of = (statements: string[]) => definition({ tasks: [{ key: "load", kind: "sql", statements }] });
    expect(definitionDifferences(of(["a", "b"]), of(["b", "a"])).map((d) => d.field)).toEqual([
      "tasks.load.statements",
    ]);
    expect(definitionDifferences(of(["a"]), of(["a", "b"]))).toHaveLength(1);
  });
});

describe("two runs", () => {
  test("the last attempt of each task, by repair pass and then attempt", () => {
    const attempts = [
      tried("load", { repair_pass: 1, state: "succeeded" }),
      tried("load", { attempt: 3, state: "failed" }),
      tried("clean", { attempt: 2, state: "failed", error_class: "DIVIDE_BY_ZERO" }),
      tried("clean", { attempt: 1, state: "failed" }),
    ];
    const { tasks } = compareRuns(side({ attempts }), side());
    expect(tasks.map((t) => t.task_key)).toEqual(["clean", "load"]);
    expect(tasks[0]).toMatchObject({ a: { attempt: 2, error_class: "DIVIDE_BY_ZERO", duration_ms: 41_000 }, b: null });
    expect(tasks[1]?.a).toMatchObject({ repair_pass: 1, attempt: 1, state: "succeeded" });
  });
  test("a task that did not start, or has not ended, has no time", () => {
    const attempts = [tried("clean", { started_at: null }), tried("load", { ended_at: null })];
    const { tasks } = compareRuns(side({ attempts }), side());
    expect(tasks.map((t) => t.a?.duration_ms)).toEqual([null, null]);
  });
  test("run parameters go by their own names", () => {
    const b = side({ run: run("run_2", { parameters: { day: "2" } }) });
    expect(compareRuns(side({ run: run("run_1", { parameters: { day: "1" } }) }), b).parameters).toEqual([
      { field: "day", a: "1", b: "2" },
    ]);
  });
  test("one version of one job has one definition, read or not; otherwise both must be known", () => {
    const unread = { definition: null };
    expect(compareRuns(side(unread), side(unread)).definition).toEqual([]);
    const next = run("run_2", { job_version: 7 });
    expect(compareRuns(side(), side({ run: next })).definition).toEqual([]);
    expect(compareRuns(side(), side({ run: next, ...unread })).definition).toBeNull();
    expect(sameVersion(run("run_1"), run("run_2", { job_id: "job_2" }))).toBe(false);
    const gone = run("run_1", { job_version: null });
    expect(sameVersion(gone, gone)).toBe(false);
  });
});
