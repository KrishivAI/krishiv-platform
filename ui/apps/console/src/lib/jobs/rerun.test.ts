// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Attempt, TaskDef } from "./model.ts";
import { repairTasks, replaySplit } from "./rerun.ts";

describe("repair and replay", () => {
  const attempt = (task_key: string, attempt: number, state: string, extra: Partial<Attempt> = {}): Attempt => ({
    id: `att_${task_key}_${attempt}`,
    task_key,
    task_kind: "sql",
    repair_pass: 0,
    attempt,
    state,
    query_ids: [],
    ...extra,
  });
  const task = (key: string, ...after: string[]): TaskDef => ({ key, kind: "sql", after });
  it("repairs the tasks that did not succeed, those never started, and every task after them", () => {
    const tasks = [task("a"), task("b", "a"), task("c", "b"), task("d", "a"), task("new")];
    const ran = [
      attempt("a", 1, "failed"),
      attempt("a", 2, "succeeded"),
      attempt("b", 1, "failed"),
      attempt("c", 1, "succeeded"),
      attempt("d", 1, "excluded"),
    ];
    expect(repairTasks(tasks, ran)).toEqual([
      { key: "b", state: "failed" },
      { key: "c", state: "succeeded" },
      { key: "new", state: undefined },
    ]);
    // The newest pass a task ran in counts, also when another task has a newer one.
    const again = [...ran, attempt("b", 1, "succeeded", { repair_pass: 1 }), attempt("new", 1, "failed")];
    expect(repairTasks(tasks, again)).toEqual([{ key: "new", state: "failed" }]);
  });
  it("splits a replay into what runs, what keeps its result and what is left out", () => {
    const tasks = [task("a"), task("side"), task("b", "a"), task("other"), task("c", "b", "side")];
    expect(replaySplit(tasks, "b")).toEqual({ runs: ["b", "c"], keeps: ["a", "side"], rest: ["other"] });
    expect(replaySplit(tasks, "other")).toEqual({ runs: ["other"], keeps: [], rest: ["a", "side", "b", "c"] });
    expect(replaySplit(tasks, "gone").runs).toEqual([]);
  });
});
