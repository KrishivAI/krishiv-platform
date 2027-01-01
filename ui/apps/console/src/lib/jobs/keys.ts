// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The jobs pages' query keys, on their own so these pages load no other page's and no other page loads them; and which
// run states still move, which one of the keys names.
const MOVING: readonly string[] = ["queued", "waiting", "running", "cancelling"];

/** Whether a run leaves this state again (`busy` in `runStateView`). */
export const moves = (state: string): boolean => MOVING.includes(state);

export const jobKeys = {
  // Jobs and runs: `run.state` is the event's subject type, and a run's end changes its
  // job's row (the strip, the last run), so the job list sits under `run` too.
  jobs: (ws: string) => ["w", ws, "run", "job", "list"] as const,
  // The coming fires of the jobs' schedules (`GET …/jobs/fires`), all or one job's; under the list's key, so whatever
  // refreshes the list after a job is created, saved, paused or resumed refreshes them too.
  jobFires: (ws: string, job?: string) => ["w", ws, "run", "job", "list", "fires", job ?? ""] as const,
  // Every job read on its own, each by the id or the name its address holds.
  eachJob: (ws: string) => ["w", ws, "run", "job", "one"] as const,
  job: (ws: string, job: string) => ["w", ws, "run", "job", "one", job] as const,
  jobVersions: (ws: string, job: string) => ["w", ws, "run", "job", "versions", job] as const,
  // One version by its number (it never changes): what a repair would run again, and what two compared runs ran.
  jobVersion: (ws: string, job: string, n: number) => ["w", ws, "run", "job", "version", job, n] as const,
  // The next fires of a schedule being typed (`GET …/jobs/fires/preview`): no event changes them, time does.
  firePreview: (ws: string, expression: string, zone: string) =>
    ["w", ws, "fires", "preview", zone, expression] as const,
  // A job's runs (`GET …/runs?job=`), a page at a time.
  jobRuns: (ws: string, job: string) => ["w", ws, "run", "list", job] as const,
  // The runs of every job in the workspace, by the filters asked for; a job's id is a text, so the object cannot be one.
  allRuns: (ws: string, asked: { state?: string; trigger?: string }) => ["w", ws, "run", "list", asked] as const,
  // A job's backfills (`GET …/jobs/{job}/backfills`) and one backfill's runs (`GET …/runs?backfill=`): a run's change
  // of state moves their counts.
  backfills: (ws: string, job: string) => ["w", ws, "run", "backfills", job] as const,
  backfillRuns: (ws: string, backfill: string) => ["w", ws, "run", "list", "backfill", backfill] as const,
  // What a backfill being typed would start (`dry_run`): asked again for every change, never kept.
  backfillPlan: (ws: string, job: string, ask: unknown) => ["w", ws, "backfill-plan", job, ask] as const,
  // One run and its task attempts (`GET …/runs/{run}`, `…/tasks`).
  run: (ws: string, run: string) => ["w", ws, "run", "one", run] as const,
  runTasks: (ws: string, run: string) => ["w", ws, "run", "one", run, "tasks"] as const,
  taskOutput: (ws: string, run: string, of: unknown) => ["w", ws, "run", "one", run, "output", of] as const,
};
