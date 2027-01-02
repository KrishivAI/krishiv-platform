// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Two runs side by side: the comparison made of the two runs, their attempts and their job versions' definitions, and
// what counts as a difference.
import type { Attempt, JobVersion, Run } from "./model.ts";

type Definition = JobVersion["definition"];
/** One field with its two values; a side that lacks it is undefined. */
export type Difference = { field: string; a?: unknown; b?: unknown };
/** The last attempt of a task in one run. */
export type ComparedAttempt = Pick<Attempt, "task_kind" | "state" | "repair_pass" | "attempt" | "error_class"> & {
  duration_ms: number | null;
};
export type ComparedTask = { task_key: string; a: ComparedAttempt | null; b: ComparedAttempt | null };
export type Comparison = {
  a: Run;
  b: Run;
  parameters: Difference[];
  /** `null`: at least one of the definitions is not known. */
  definition: Difference[] | null;
  tasks: ComparedTask[];
};

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** The same JSON: the order of an object's fields says nothing, and a null field is one that is not set. */
function sameJson(a: unknown, b: unknown): boolean {
  if (a == null || b == null) return a == null && b == null;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((v, i) => sameJson(v, b[i]));
  if (isObject(a) && isObject(b)) return differingKeys(a, b).length === 0;
  return a === b;
}

/** A field's value; a step or parameter may be named `constructor`, which every object has. */
const at = (of: Record<string, unknown>, k: string) => (Object.hasOwn(of, k) ? of[k] : undefined);

function differingKeys(a: Record<string, unknown>, b: Record<string, unknown>): string[] {
  return [...new Set([...Object.keys(a), ...Object.keys(b)])].filter((k) => !sameJson(at(a, k), at(b, k))).sort();
}

const differences = (a: Record<string, unknown>, b: Record<string, unknown>, prefix = ""): Difference[] =>
  differingKeys(a, b).map((k) => ({ field: prefix + k, a: at(a, k), b: at(b, k) }));

/** The fields two definitions differ in: `compute`, `parameters.day`, `tasks.load.statements`, or a whole `tasks.load`. */
export function definitionDifferences(a: Definition, b: Definition): Difference[] {
  const { tasks: aTasks, parameters: aParameters, ...aRest } = a;
  const { tasks: bTasks, parameters: bParameters, ...bRest } = b;
  const byKey = (tasks: Definition["tasks"]) => new Map(tasks.map((t) => [t.key, t]));
  const left = byKey(aTasks);
  const right = byKey(bTasks);
  const tasks = [...new Set([...left.keys(), ...right.keys()])].sort().flatMap((key): Difference[] => {
    const x = left.get(key);
    const y = right.get(key);
    return x && y ? differences(x, y, `tasks.${key}.`) : [{ field: `tasks.${key}`, a: x, b: y }];
  });
  return [...differences(aRest, bRest), ...differences(aParameters ?? {}, bParameters ?? {}, "parameters."), ...tasks];
}

function lastAttempts(attempts: readonly Attempt[]): Map<string, ComparedAttempt> {
  const last = new Map<string, Attempt>();
  for (const t of attempts) {
    const seen = last.get(t.task_key);
    if (!seen || t.repair_pass > seen.repair_pass || (t.repair_pass === seen.repair_pass && t.attempt > seen.attempt))
      last.set(t.task_key, t);
  }
  return new Map(
    [...last].map(([key, { task_kind, state, repair_pass, attempt, error_class, started_at, ended_at }]) => {
      const took = started_at && ended_at ? Date.parse(ended_at) - Date.parse(started_at) : NaN;
      const duration_ms = Number.isFinite(took) ? Math.max(0, took) : null;
      return [key, { task_kind, state, repair_pass, attempt, error_class, duration_ms }];
    }),
  );
}

/** One side: a run, its attempts, and its version's definition (`null` when it cannot be read). */
export type Side = { run: Run; attempts: readonly Attempt[]; definition: Definition | null };

/** Whether two runs ran the same version of the same job, so their definitions need no reading. */
export const sameVersion = (a: Run, b: Run): boolean =>
  a.job_id === b.job_id && a.job_version != null && a.job_version === b.job_version;

export function compareRuns(a: Side, b: Side): Comparison {
  const left = lastAttempts(a.attempts);
  const right = lastAttempts(b.attempts);
  let definition: Difference[] | null = null;
  if (sameVersion(a.run, b.run)) definition = [];
  else if (a.definition && b.definition) definition = definitionDifferences(a.definition, b.definition);
  return {
    a: a.run,
    b: b.run,
    parameters: differences(a.run.parameters, b.run.parameters),
    definition,
    tasks: [...new Set([...left.keys(), ...right.keys()])]
      .sort()
      .map((key) => ({ task_key: key, a: left.get(key) ?? null, b: right.get(key) ?? null })),
  };
}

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

/** A task that differs: it ran in one run only, or its outcome, its definition or its time does. */
export function taskDiffers(t: ComparedTask, definition: Comparison["definition"]): boolean {
  if (taskChanged(definition, t.task_key)) return true;
  if (!t.a || !t.b) return Boolean(t.a) !== Boolean(t.b);
  return t.a.state !== t.b.state || tookApart(t.a.duration_ms, t.b.duration_ms);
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
