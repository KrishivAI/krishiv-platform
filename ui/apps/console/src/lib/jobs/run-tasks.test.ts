// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Attempt } from "./model.ts";
import { runTasks, shownTask } from "./run-tasks.ts";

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

describe("the tasks of a run", () => {
  it("lists the cause first, then other failures, running tasks and the rest by name", () => {
    const tasks = runTasks([
      attempt("a", 1, "succeeded"),
      attempt("b", 1, "running"),
      attempt("c", 1, "failed", { ended_at: "2026-12-11T10:05:00Z" }),
      attempt("d", 1, "failed", { ended_at: "2026-12-11T10:01:00Z" }),
      attempt("aa", 1, "upstream_failed"),
    ]);
    expect(tasks.map((t) => t.key)).toEqual(["d", "c", "b", "a", "aa"]);
  });
  it("shows a task by the newest attempt of its newest repair pass", () => {
    const [task] = runTasks([
      attempt("a", 2, "failed"),
      attempt("a", 1, "succeeded", { repair_pass: 1 }),
      attempt("a", 1, "failed"),
    ]);
    expect(task?.latest.state).toBe("succeeded");
    expect(task?.attempts.map((a) => `${a.repair_pass}.${a.attempt}`)).toEqual(["1.1", "0.2", "0.1"]);
  });
  it("shows the chosen task, or the first when none or one that is gone is chosen", () => {
    const tasks = runTasks([attempt("a", 1, "succeeded"), attempt("b", 1, "failed")]);
    expect(shownTask(tasks, "a")?.key).toBe("a");
    expect(shownTask(tasks, undefined)?.key).toBe("b");
    expect(shownTask(tasks, "gone")?.key).toBe("b");
    expect(shownTask([], "a")).toBeUndefined();
  });
});
