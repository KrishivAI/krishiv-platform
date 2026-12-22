// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The jobs pages' query keys, on their own so these pages load no other page's and no other page loads them.
export const jobKeys = {
  // Jobs and runs: `run.state` is the event's subject type, and a run's end changes its
  // job's row (the strip, the last run), so the job list sits under `run` too.
  jobs: (ws: string) => ["w", ws, "run", "job", "list"] as const,
  // The coming fires of the jobs' schedules (`GET …/jobs/fires`), all or one job's; under the list's key, so whatever
  // refreshes the list after a job is created, saved, paused or resumed refreshes them too.
  jobFires: (ws: string, job?: string) => ["w", ws, "run", "job", "list", "fires", job ?? ""] as const,
  job: (ws: string, job: string) => ["w", ws, "run", "job", "one", job] as const,
  jobVersions: (ws: string, job: string) => ["w", ws, "run", "job", "versions", job] as const,
  // One version's definition by its number: a version never changes, so it sits under no event's key.
  jobDefinition: (ws: string, job: string, version: number) => ["w", ws, "job-definition", job, version] as const,
  // The next fires of a schedule being typed (`GET …/jobs/fires/preview`): no event changes them, time does.
  firePreview: (ws: string, expression: string, zone: string) =>
    ["w", ws, "fires", "preview", zone, expression] as const,
  // A job's runs (`GET …/runs?job=`), a page at a time.
  jobRuns: (ws: string, job: string) => ["w", ws, "run", "list", job] as const,
  // One run and its task attempts (`GET …/runs/{run}`, `…/tasks`).
  run: (ws: string, run: string) => ["w", ws, "run", "one", run] as const,
  runTasks: (ws: string, run: string) => ["w", ws, "run", "one", run, "tasks"] as const,
};
