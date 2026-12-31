// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A saved job as the editor's form, and the edit as a `PATCH`. Apart from `form.ts`, so that the new-job route, which
// needs neither, does not load them.
import { definitionOf, OVERLAPS, TASK_KINDS, type JobDefinition, type JobFormValues } from "./form.ts";
import type { Job } from "./model";

/** Seconds as the minutes a field shows (up to 3 decimals), or "" for none. */
function minutes(seconds: number | null | undefined): string {
  return seconds == null ? "" : String(Math.round((seconds / 60) * 1000) / 1000);
}

/** The form of a saved job, as its current version reads. */
export function jobForm(job: Job): JobFormValues {
  const { tasks, triggers, parameters, timeout_seconds, compute, ...saved } = job.definition;
  return {
    name: job.name,
    tasks: tasks.map((t) => ({
      key: t.key,
      known: t.key,
      kind: TASK_KINDS.find((k) => k === t.kind) ?? "sql",
      statements: t.statements && t.statements.length > 0 ? [...t.statements] : [""],
      file: t.file ?? "",
      expression: t.expression ?? "",
      job: t.job ?? "",
      ...(t.when && Object.keys(t.when).length > 0 ? { when: { ...t.when } } : {}),
      after: [...(t.after ?? [])],
      retries: String(t.retries ?? 0),
      backoff: t.retry_backoff_seconds == null ? "" : String(t.retry_backoff_seconds),
      timeoutMin: minutes(t.timeout_seconds),
      saved: {
        key: t.key,
        run_if: t.run_if,
        capture_result: t.capture_result,
        ingest: t.ingest,
        image: t.image,
        command: t.command,
        parameters: t.parameters,
        items: t.items,
        concurrency: t.concurrency,
        task: t.task,
      },
    })),
    triggers: (triggers ?? []).map((t) => ({
      // The API's schema names only `cron`: a trigger of another kind has none of these.
      expression: t.expression ?? "",
      timeZone: t.time_zone ?? "",
      overlap: OVERLAPS.find((o) => o === t.overlap) ?? "skip",
      ...((t.kind as string) === "cron" ? {} : { saved: t }),
    })),
    parameters: Object.entries(parameters ?? {}).map(([name, value]) => ({ name, value })),
    timeoutMin: minutes(timeout_seconds),
    compute: compute ?? "auto",
    saved,
  };
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** `mine` with what is in it as in `was` taken from `now`. */
function follow<T extends object>(mine: T, was: T, now: T, but: readonly (keyof T)[] = []): T {
  const out = { ...now };
  for (const k of Object.keys({ ...was, ...mine }) as (keyof T)[])
    if (but.includes(k) || !same(mine[k], was[k])) out[k] = mine[k];
  return out;
}

/** What is typed (`v`, from the job `before`), on the version someone else saved meanwhile (`fresh`): only what this
 *  person changed is theirs, and the rest, also what the form does not show, is as that version has it. Steps,
 *  schedules and parameters are this person's lists once one of them was changed. */
export function rebase(v: JobFormValues, before: Job, fresh: Job): JobFormValues {
  const was = jobForm(before);
  const now = jobForm(fresh);
  const out = follow(v, was, now);
  if (!same(v.tasks, was.tasks))
    out.tasks = v.tasks.map((t) => {
      const by = (all: JobFormValues) => all.tasks.find((o) => o.saved?.key === t.saved?.key);
      const [a, b] = t.saved ? [by(was), by(now)] : [];
      // Of another kind by now, its fields are not the ones that were changed. What a step follows goes with the list.
      return a && b && a.kind === b.kind ? follow(t, a, b, ["key", "known", "after"]) : t;
    });
  return out;
}

/** The `PATCH` body: only what changed (a merge patch); a definition is sent whole and makes the next version. */
export function patchOf(v: JobFormValues, before: Job): { name?: string; definition?: JobDefinition } {
  const out: { name?: string; definition?: JobDefinition } = {};
  if (v.name.trim() !== before.name) out.name = v.name.trim();
  const def = definitionOf(v);
  if (JSON.stringify(def) !== JSON.stringify(definitionOf(jobForm(before)))) out.definition = def;
  return out;
}
