// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What only the Repair and Replay dialogs need, and one version's query, which Compare runs reads too. Apart from
// `model.ts` and `queries.ts`, which every job page loads: `Rerun.svelte` is loaded when a finished run is open, and
// this with it.
import { api, ApiError, body } from "#lib/api/client.ts";
import { jobKeys } from "./keys.ts";
import type { Attempt, JobVersion, TaskDef } from "./model.ts";

/**
 * One version of a job by its number, or `null` when the job no longer lists it, is deleted or cannot be read; a version
 * never changes.
 */
export const jobVersionQuery = (ws: string, job: string, n: number, enabled: boolean) => ({
  queryKey: jobKeys.jobVersion(ws, job, n),
  queryFn: async (): Promise<JobVersion | null> => {
    let token: string | null | undefined;
    try {
      do {
        const query = { page_size: 1000, ...(token ? { page_token: token } : {}) };
        const page = body(
          await api.GET("/api/v1/w/{ws}/jobs/{job}/versions", { params: { path: { ws, job }, query } }),
        );
        const found = page.items.find((v) => v.number === n);
        if (found) return found;
        token = page.next_page_token;
      } while (token);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 404)) throw e;
    }
    return null;
  },
  enabled,
  staleTime: Infinity,
});

/** Each task's last attempt in any repair pass: the newest pass it ran in, then its last attempt there. */
export function lastAttempts(attempts: readonly Attempt[]): Map<string, Attempt> {
  const last = new Map<string, Attempt>();
  for (const a of attempts) {
    const seen = last.get(a.task_key);
    if (!seen || a.repair_pass > seen.repair_pass || (a.repair_pass === seen.repair_pass && a.attempt > seen.attempt))
      last.set(a.task_key, a);
  }
  return last;
}

/** `from` and every task that comes after one of them, however far. */
function withDownstream(tasks: readonly TaskDef[], from: Iterable<string>): Set<string> {
  const set = new Set(from);
  for (let before = -1; before !== set.size;) {
    before = set.size;
    for (const t of tasks) if ((t.after ?? []).some((k) => set.has(k))) set.add(t.key);
  }
  return set;
}

/** One task a repair runs, and the state of its last attempt; none for a task the run never started. */
export type RepairTask = { key: string; state?: string };

/**
 * The tasks Repair runs, in the definition's order: each whose last attempt did not end `succeeded` or `excluded`,
 * each with no attempt, and every task after one of those.
 */
export function repairTasks(tasks: readonly TaskDef[], attempts: readonly Attempt[]): RepairTask[] {
  const last = lastAttempts(attempts);
  const done = (key: string) => ["succeeded", "excluded"].includes(last.get(key)?.state ?? "");
  const runs = withDownstream(
    tasks,
    tasks.map((t) => t.key).filter((key) => !done(key)),
  );
  return tasks.filter((t) => runs.has(t.key)).map((t) => ({ key: t.key, state: last.get(t.key)?.state }));
}

/**
 * What a replay from `from` does with each task, in the definition's order: `runs` it and every task after it,
 * `keeps` the results of the tasks those need, and leaves the `rest` out.
 */
export function replaySplit(
  tasks: readonly TaskDef[],
  from: string,
): { runs: string[]; keeps: string[]; rest: string[] } {
  const keys = tasks.map((t) => t.key);
  const runs = withDownstream(tasks, keys.includes(from) ? [from] : []);
  const needed = new Set(runs);
  for (let before = -1; before !== needed.size;) {
    before = needed.size;
    for (const t of tasks) if (needed.has(t.key)) for (const k of t.after ?? []) needed.add(k);
  }
  return {
    runs: keys.filter((k) => runs.has(k)),
    keeps: keys.filter((k) => needed.has(k) && !runs.has(k)),
    rest: keys.filter((k) => !needed.has(k)),
  };
}
