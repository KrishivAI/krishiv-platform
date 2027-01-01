// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A saved job as the editor's form, and the edit as a `PATCH`. Apart from `form.ts`, so that the new-job route, which
// needs neither, does not load them.
import {
  definitionOf,
  emptyDbt,
  OVERLAPS,
  TASK_KINDS,
  type DbtValues,
  type JobDefinition,
  type JobFormValues,
  type Overlap,
} from "./form.ts";
import type { Job } from "./model";

/** Seconds as the minutes a field shows (up to 3 decimals), or "" for none. */
function minutes(seconds: number | null | undefined): string {
  return seconds == null ? "" : String(Math.round((seconds / 60) * 1000) / 1000);
}

type SavedDbt = JobDefinition["tasks"][number]["dbt"];

/** A saved dbt task's fields; those of a new one for a task of another type. */
function dbtForm(d: SavedDbt): DbtValues {
  if (!d) return emptyDbt();
  const { vars, ...fields } = d;
  const set = Object.fromEntries(Object.entries(fields).filter(([, v]) => v != null));
  const text = vars && Object.keys(vars).length > 0 ? JSON.stringify(vars, null, 2) : "";
  return { ...emptyDbt(), ...set, vars: text };
}

/** The form of a saved job, as its current version reads. */
export function jobForm(job: Job): JobFormValues {
  const d = job.definition;
  return {
    name: job.name,
    tasks: d.tasks.map((t) => ({
      key: t.key,
      known: t.key,
      kind: TASK_KINDS.find((k) => k === t.kind) ?? "sql",
      statements: t.statements && t.statements.length > 0 ? [...t.statements] : [""],
      file: t.file ?? "",
      expression: t.expression ?? "",
      job: t.job ?? "",
      dbt: dbtForm(t.dbt),
      ...(t.when && Object.keys(t.when).length > 0 ? { when: { ...t.when } } : {}),
      after: [...(t.after ?? [])],
      retries: String(t.retries ?? 0),
      backoff: t.retry_backoff_seconds == null ? "" : String(t.retry_backoff_seconds),
      timeoutMin: minutes(t.timeout_seconds),
      ...(t.run_if ||
      t.capture_result ||
      t.parameters ||
      t.items ||
      t.concurrency ||
      t.task ||
      t.ingest ||
      t.image ||
      t.command
        ? {
            saved: {
              run_if: t.run_if,
              capture_result: t.capture_result,
              ingest: t.ingest,
              ...(t.parameters ? { parameters: { ...t.parameters } } : {}),
              ...(t.items ? { items: t.items } : {}),
              ...(t.concurrency ? { concurrency: t.concurrency } : {}),
              ...(t.task ? { task: t.task } : {}),
              ...(t.image ? { image: t.image } : {}),
              ...(t.command ? { command: [...t.command] } : {}),
            },
          }
        : {}),
    })),
    triggers: (d.triggers ?? []).map((t) => ({
      expression: t.expression,
      timeZone: t.time_zone,
      overlap: (OVERLAPS as readonly string[]).includes(t.overlap ?? "") ? (t.overlap as Overlap) : "skip",
    })),
    parameters: Object.entries(d.parameters ?? {}).map(([name, value]) => ({ name, value })),
    timeoutMin: minutes(d.timeout_seconds),
    compute: d.compute ?? "auto",
  };
}

/** The `PATCH` body: only what changed (a merge patch); a definition is sent whole and makes the next version. */
export function patchOf(v: JobFormValues, before: Job): { name?: string; definition?: JobDefinition } {
  const out: { name?: string; definition?: JobDefinition } = {};
  if (v.name.trim() !== before.name) out.name = v.name.trim();
  const def = definitionOf(v);
  if (JSON.stringify(def) !== JSON.stringify(definitionOf(jobForm(before)))) out.definition = def;
  return out;
}
