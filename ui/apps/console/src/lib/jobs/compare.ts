// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Two runs side by side (`GET …/runs/{a}/comparison?with={b}`): what counts as a
// difference.
import type { components } from "#lib/api/schema.gen.ts";

export type Comparison = components["schemas"]["RunComparison"];
export type Difference = components["schemas"]["Difference"];
export type ComparedTask = components["schemas"]["TaskComparison"];
export type ComparedAttempt = components["schemas"]["ComparedAttempt"];

/** More than a tenth apart, of the larger. A figure that is not known is no difference. */
export function farApart(a: number | null | undefined, b: number | null | undefined): boolean {
  if (a == null || b == null) return false;
  return Math.abs(a - b) > Math.max(a, b) * 0.1;
}

/** Times of less than a second apart are the same whatever their ratio: 20 ms and 40 ms say nothing. */
const tookApart = (a: number | null | undefined, b: number | null | undefined) =>
  farApart(a, b) && Math.abs((a ?? 0) - (b ?? 0)) >= 1_000;

/** Whether the definition of a task changed; `undefined` when the definitions could not be compared. */
export function taskChanged(definition: Comparison["definition"], key: string): boolean | undefined {
  // A task's key has no dot, so the name of a field has one reading.
  return definition?.some((d) => d.field === `tasks.${key}` || d.field.startsWith(`tasks.${key}.`));
}

/** A task that differs: it ran in one run only, or its outcome, its definition, its time, rows or bytes do. */
export function taskDiffers(t: ComparedTask, definition: Comparison["definition"]): boolean {
  if (taskChanged(definition, t.task_key)) return true;
  if (!t.a || !t.b) return Boolean(t.a) !== Boolean(t.b);
  return (
    t.a.state !== t.b.state ||
    tookApart(t.a.duration_ms, t.b.duration_ms) ||
    farApart(t.a.rows_written, t.b.rows_written) ||
    farApart(t.a.rows_read, t.b.rows_read) ||
    farApart(t.a.bytes_scanned, t.b.bytes_scanned)
  );
}

/** What differs, for the page's first sentence. Undefined: not known to be the same or different. */
export type Facts = {
  job: boolean;
  outcome: boolean;
  version: boolean | undefined;
  definition: boolean | undefined;
  parameters: boolean;
  tasks: number;
};

export function factsOf(c: Comparison): Facts {
  // Two jobs have version numbers of their own, and a deleted job has none.
  const versions = c.a.job_id === c.b.job_id && c.a.job_version != null && c.b.job_version != null;
  return {
    job: c.a.job_id !== c.b.job_id,
    outcome: c.a.state !== c.b.state,
    version: versions ? c.a.job_version !== c.b.job_version : undefined,
    definition: c.definition ? c.definition.length > 0 : undefined,
    parameters: c.parameters.length > 0,
    tasks: c.tasks.filter((t) => taskDiffers(t, c.definition)).length,
  };
}
