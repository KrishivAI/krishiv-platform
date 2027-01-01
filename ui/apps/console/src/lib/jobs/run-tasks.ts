// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A run's tasks for the run page: one entry per task with its attempts, the one to look at first on top.

import { attemptStateView, firstFailure, type Attempt } from "./model.ts";

export type RunTask = {
  key: string;
  /** The newest attempt of the newest repair pass: what the list shows. */
  latest: Attempt;
  /** Every attempt, the newest first. */
  attempts: Attempt[];
};

const newestFirst = (a: Attempt, b: Attempt) => b.repair_pass - a.repair_pass || b.attempt - a.attempt;

/** Where a task stands in the list: what broke, then what runs, then the rest. */
function rank(task: RunTask, cause: string | undefined): number {
  if (task.key === cause) return 0;
  const { state } = task.latest;
  if (state === "failed" || state === "timed_out" || state === "lost") return 1;
  return attemptStateView(state).busy ? 2 : 3;
}

/** The tasks of a run, the task that broke it first, then other failures, running tasks and the rest by name. */
export function runTasks(attempts: readonly Attempt[]): RunTask[] {
  const byKey = new Map<string, Attempt[]>();
  for (const a of attempts) {
    const of = byKey.get(a.task_key);
    if (of) of.push(a);
    else byKey.set(a.task_key, [a]);
  }
  const tasks = [...byKey].flatMap(([key, of]) => {
    const sorted = of.sort(newestFirst);
    const latest = sorted[0];
    return latest ? [{ key, latest, attempts: sorted }] : [];
  });
  const cause = firstFailure(attempts)?.task_key;
  return tasks.sort((a, b) => rank(a, cause) - rank(b, cause) || a.key.localeCompare(b.key));
}

/** The task whose details show: the chosen one while the run still has it, else the first of the list. */
export function shownTask(tasks: readonly RunTask[], chosen: string | undefined): RunTask | undefined {
  return tasks.find((t) => t.key === chosen) ?? tasks[0];
}
