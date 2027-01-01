// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The run page's address, chosen attempt, graph and timeline, and the job page's grid of runs by task.
import { describe, expect, it } from "vitest";
import type { Attempt, TaskDef } from "./model.ts";
import { runTasks } from "./run-tasks.ts";
import { gridCells, gridTasks, parseRunView, runGraph, runViewSearch, shownAttempt, timelineRows } from "./run-view.ts";

const attempt = (task_key: string, n: number, state: string, extra: Partial<Attempt> = {}) =>
  ({
    id: `${task_key}-${n}`,
    task_key,
    task_kind: "sql",
    repair_pass: 0,
    attempt: n,
    state,
    query_ids: [],
    error_class: null,
    started_at: `2026-11-27T02:0${n}:00Z`,
    ended_at: `2026-11-27T02:0${n}:30Z`,
    ...extra,
  }) as Attempt;

const attempts = [
  attempt("extract", 1, "failed"),
  attempt("extract", 2, "succeeded"),
  attempt("aggregate", 1, "upstream_failed", { started_at: null }),
];

describe("the address", () => {
  it("keeps the task and an older attempt", () => {
    const view = { task: "a b", attempt: { pass: 1, attempt: 2 } };
    expect(parseRunView(new URLSearchParams(runViewSearch(view)))).toEqual(view);
    expect(runViewSearch({})).toBe("");
  });
  it("drops an attempt that is no attempt, or has no task", () => {
    expect(parseRunView(new URLSearchParams("task=a&attempt=x"))).toEqual({ task: "a" });
    expect(parseRunView(new URLSearchParams("attempt=0.1")).attempt).toBeUndefined();
  });
});

describe("the chosen attempt", () => {
  const [extract] = runTasks(attempts).filter((t) => t.key === "extract");
  it("is the one asked for, else the newest", () => {
    expect(shownAttempt(extract!, { task: "extract", attempt: { pass: 0, attempt: 1 } }).id).toBe("extract-1");
    expect(shownAttempt(extract!, { task: "extract" }).id).toBe("extract-2");
    expect(shownAttempt(extract!, { task: "extract", attempt: { pass: 3, attempt: 1 } }).id).toBe("extract-2");
  });
  it("is the newest when the address names a task the run does not have", () => {
    expect(shownAttempt(extract!, { task: "gone", attempt: { pass: 0, attempt: 1 } }).id).toBe("extract-2");
  });
});

describe("the graph", () => {
  const defined = [
    { key: "extract", kind: "sql" },
    { key: "aggregate", kind: "sql", after: ["extract"] },
    { key: "report", kind: "condition", after: ["aggregate", "gone"], when: { aggregate: false } },
  ] as TaskDef[];
  it("has the version's tasks and what each did, and an edge for each order that is there", () => {
    const { nodes, edges } = runGraph(
      defined,
      runTasks([...attempts, attempt("added", 1, "succeeded")]),
      true,
      (a) => a.id,
    );
    expect(nodes.map((n) => n.id)).toEqual(["extract", "aggregate", "report", "added"]);
    expect(nodes[0]).toMatchObject({ under: "extract-2", state: { tone: "ok" } });
    expect(nodes[2]!.state?.word).toBe("Did not run");
    expect(edges).toEqual([
      { from: "extract", to: "aggregate" },
      { from: "aggregate", to: "report", label: "false" },
    ]);
  });
  it("names no branch for a step that is on none of the condition named constructor", () => {
    const tasks = [
      { key: "constructor", kind: "condition" },
      { key: "load", kind: "sql", after: ["constructor"], when: {} },
    ] as unknown as TaskDef[];
    expect(runGraph(tasks, [], false, () => undefined).edges).toEqual([{ from: "constructor", to: "load" }]);
  });
  it("says of a task without an attempt that it has not started while the run goes on", () => {
    expect(runGraph(defined, [], false, () => undefined).nodes[0]!.state?.word).toBe("Not started");
  });
});

describe("the timeline", () => {
  it("has a bar for each attempt that started, and no row for a task that never did", () => {
    const rows = timelineRows(runTasks(attempts), (task) => `?task=${task}`);
    expect(rows.map((r) => [r.id, r.bars.length, r.href])).toEqual([["extract", 2, "?task=extract"]]);
    expect(rows[0]!.bars[0]!.from).toBeLessThan(rows[0]!.bars[1]!.from);
  });
  it("leaves the end of a running attempt open", () => {
    const [row] = timelineRows(runTasks([attempt("a", 1, "running", { ended_at: null })]), () => "");
    expect(row!.bars[0]).not.toHaveProperty("to");
  });
});

describe("the grid of runs", () => {
  it("shows each task's newest attempt, and the tasks only older runs had last", () => {
    const now = gridCells(attempts);
    expect(now.get("extract")?.tone).toBe("ok");
    expect(now.get("aggregate")?.tone).toBe("plain");
    const old = gridCells([attempt("removed", 1, "failed")]);
    expect(gridTasks(["extract", "aggregate", "report"], [now, old]).map((t) => t.id)).toEqual([
      "extract",
      "aggregate",
      "report",
      "removed",
    ]);
  });
});
