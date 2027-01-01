// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The job editor's values and checks. The
// form holds text as typed; `definitionOf` turns it into the `JobDefinition` the server takes. Problems are keyed by
// the server's own JSON pointers (`/name`, `/definition/tasks/0/key` …), so a problem found here and one the server
// sends land on the same field. The checks here are those of the server's `JobDefinition::check` that need no cron
// evaluator: a schedule's expression and time zone are checked by the server alone.
import type { components } from "#lib/api/schema.gen.ts";
import * as em from "#lib/i18n/gen/jobs-edit.ts";

export type JobDefinition = components["schemas"]["JobDefinition"];
type TaskDefinition = components["schemas"]["TaskDefinition"];
type DbtDefinition = components["schemas"]["DbtDefinition"];

/** Most tasks and triggers of one job and most retries of one task (the server's `definition.rs`). */
export const MAX_TASKS = 100;
export const MAX_TRIGGERS = 10;
export const MAX_RETRIES = 10;
/** A retry's first wait when none is given (the server's `default_backoff`). */
export const DEFAULT_BACKOFF = 30;
/** Most threads and the longest time limit, in minutes, of a dbt task (the server's `dbt.rs`). */
export const MAX_DBT_THREADS = 16;
export const MAX_DBT_MINUTES = 15;
export const DBT_COMMANDS = ["build", "run", "test", "seed", "snapshot"] as const;
const MAX_NAME_CHARS = 128;
export const TASK_KINDS = ["sql", "python", "condition", "run_job", "for_each", "container", "ingest", "dbt"] as const;
export type TaskKind = (typeof TASK_KINDS)[number];
export const OVERLAPS = ["skip", "queue", "replace"] as const;
export type Overlap = (typeof OVERLAPS)[number];

/** A dbt task's fields by the server's names; one left empty is not sent. */
export type DbtValues = {
  project: string;
  /** One of `DBT_COMMANDS`, or a saved one this page does not know. */
  command: string;
  select: string;
  exclude: string;
  full_refresh: boolean;
  target_catalog: string;
  target_schema: string;
  /** dbt's variables, as the text of a JSON object. */
  vars: string;
  threads: number;
};

export type TaskValues = {
  key: string;
  /** The key the other tasks' `after` lists know this task by: it follows `key` once no other task has it. */
  known: string;
  kind: TaskKind;
  /** A SQL task's statements, one per box, in order. */
  statements: string[];
  /** A Python task's file. */
  file: string;
  /** A condition task's expression. */
  expression: string;
  /** A run_job task's job, by id or name. */
  job: string;
  /** What a dbt task runs. */
  dbt: DbtValues;
  /** The branch the task is on, which the form does not show: it follows the keys of `after`. */
  when?: Record<string, boolean>;
  after: string[];
  retries: string;
  backoff: string;
  timeoutMin: string;
  /** What the saved task says that the form does not show: sent back as it came. */
  saved?: Pick<
    TaskDefinition,
    "run_if" | "parameters" | "items" | "concurrency" | "task" | "capture_result" | "ingest" | "image" | "command"
  >;
};
export type TriggerValues = { expression: string; timeZone: string; overlap: Overlap };
export type ParameterValues = { name: string; value: string };
export type JobFormValues = {
  name: string;
  tasks: TaskValues[];
  triggers: TriggerValues[];
  parameters: ParameterValues[];
  timeoutMin: string;
  compute: string;
};
/** Problems by JSON pointer. */
export type Problems = Record<string, string>;

export function emptyDbt(): DbtValues {
  return {
    project: "",
    command: "build",
    select: "",
    exclude: "",
    full_refresh: false,
    target_catalog: "",
    target_schema: "",
    vars: "",
    threads: 4,
  };
}

export function emptyTask(key = ""): TaskValues {
  return {
    key,
    known: key,
    kind: "sql",
    statements: [""],
    file: "",
    expression: "",
    job: "",
    dbt: emptyDbt(),
    after: [],
    retries: "0",
    backoff: "",
    timeoutMin: "",
  };
}

export function emptyTrigger(timeZone: string): TriggerValues {
  return { expression: "0 2 * * *", timeZone, overlap: "skip" };
}

export function emptyJobForm(): JobFormValues {
  return { name: "", tasks: [emptyTask("main")], triggers: [], parameters: [], timeoutMin: "", compute: "auto" };
}

/** A whole number at least `min`, or undefined for text that is not one. */
function whole(text: string, min: number): number | undefined {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return undefined;
  const n = Number(t);
  return Number.isSafeInteger(n) && n >= min ? n : undefined;
}

/** Minutes as whole seconds (at least 1), or undefined for text that is not a positive number. */
function seconds(text: string): number | undefined {
  const t = text.trim();
  if (!/^\d+(\.\d{1,3})?$/.test(t)) return undefined;
  const s = Math.round(Number(t) * 60);
  return s >= 1 ? s : undefined;
}

/** Whether a dbt command can rebuild in full. */
export const takesFullRefresh = (command: string): boolean => ["build", "run", "seed"].includes(command);

/** The variables a text says: undefined when it is empty, null when it is not a JSON object. */
function dbtVars(text: string): Record<string, unknown> | null | undefined {
  if (text.trim() === "") return undefined;
  try {
    const v: unknown = JSON.parse(text);
    return typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown> | null) : null;
  } catch {
    return null;
  }
}

/** A dbt task's own object: what is left empty or off is not sent. */
function dbtOf(d: DbtValues): DbtDefinition {
  const all = { ...d, full_refresh: d.full_refresh && takesFullRefresh(d.command), vars: dbtVars(d.vars) };
  return Object.fromEntries(
    Object.entries(all)
      .map(([k, v]) => [k, typeof v === "string" ? v.trim() : v] as const)
      .filter(([, v]) => v),
  ) as DbtDefinition;
}

/** The fields only the task's own type has. */
function ownFields(
  t: TaskValues,
): Pick<
  TaskDefinition,
  | "statements"
  | "file"
  | "expression"
  | "job"
  | "parameters"
  | "items"
  | "concurrency"
  | "task"
  | "ingest"
  | "image"
  | "command"
  | "dbt"
> {
  if (t.kind === "sql") return { statements: t.statements.map((s) => s.trim()).filter((s) => s !== "") };
  if (t.kind === "python") return { file: t.file.trim() };
  if (t.kind === "condition") return { expression: t.expression.trim() };
  if (t.kind === "dbt") return { dbt: dbtOf(t.dbt) };
  if (t.kind === "ingest") return { ingest: t.saved?.ingest };
  if (t.kind === "container") return { image: t.saved?.image, command: t.saved?.command };
  if (t.kind === "run_job")
    return { job: t.job.trim(), ...(t.saved?.parameters ? { parameters: t.saved.parameters } : {}) };
  const { items, concurrency, task } = t.saved ?? {};
  return { ...(items ? { items } : {}), ...(concurrency ? { concurrency } : {}), ...(task ? { task } : {}) };
}

/** The task's `when`, of the tasks it still follows. */
function branchOf(t: TaskValues): Pick<TaskDefinition, "when"> {
  const on = Object.entries(t.when ?? {}).filter(([up]) => t.after.includes(up));
  return on.length > 0 ? { when: Object.fromEntries(on) } : {};
}

/** The definition the form describes; fields that do not parse are left out (`check` names them). */
export function definitionOf(v: JobFormValues): JobDefinition {
  const parameters: Record<string, string> = {};
  for (const p of v.parameters) if (p.name.trim() !== "") parameters[p.name.trim()] = p.value;
  return {
    tasks: v.tasks.map((t) => ({
      key: t.key.trim(),
      kind: t.kind,
      ...ownFields(t),
      after: t.after,
      ...branchOf(t),
      // The server refuses a condition on tasks the task does not name.
      ...(t.after.length > 0 && t.saved?.run_if ? { run_if: t.saved.run_if } : {}),
      // Only a SQL task may keep its result.
      ...(t.kind === "sql" && t.saved?.capture_result ? { capture_result: true } : {}),
      retries: whole(t.retries, 0) ?? 0,
      retry_backoff_seconds: whole(t.backoff, 0) ?? DEFAULT_BACKOFF,
      timeout_seconds: seconds(t.timeoutMin) ?? null,
    })),
    triggers: v.triggers.map((t) => ({
      kind: "cron",
      expression: t.expression.trim(),
      time_zone: t.timeZone,
      overlap: t.overlap,
    })),
    parameters,
    timeout_seconds: seconds(v.timeoutMin) ?? null,
    compute: v.compute.trim() || "auto",
  };
}

const KEY = /^[a-z][a-z0-9_]{0,63}$/;

/** A volume or a folder in it, as the server's `project_ok` reads it but for the length. */
const DBT_PROJECT =
  /^(\/Volumes(\/[^/\p{Cc}\p{Cn}\p{Co}]+){3}|vol:\/\/[^./\p{Cc}\p{Cn}\p{Co}]+(\.[^./\p{Cc}\p{Cn}\p{Co}]+){2})(\/(?!\.{1,2}(\/|$))[^/\\\p{Cc}]+)*\/?$/u;

/** `auto`, `shared:<name>` or `job:<size>`, as the server's `compute_ok` reads it. */
const COMPUTE = /^(auto|(shared|job):.+)$/s;

/** The index of a task on a cycle of `after` lists (Kahn's algorithm), if any; keys are unique and known. */
function firstInCycle(tasks: readonly TaskValues[]): number | undefined {
  const waiting = tasks.map((t) => new Set(t.after).size);
  const ready = waiting.flatMap((n, i) => (n === 0 ? [i] : []));
  let done = 0;
  while (ready.length > 0) {
    const i = ready.pop() as number;
    done++;
    const key = tasks[i]?.key.trim();
    tasks.forEach((t, j) => {
      if (new Set(t.after).has(key ?? "") && --waiting[j] === 0) ready.push(j);
    });
  }
  return done === tasks.length ? undefined : waiting.findIndex((n) => n > 0);
}

/** Every problem the form has that the server would also find, by JSON pointer; empty when it can be sent. */
export function check(v: JobFormValues): Problems {
  const p: Problems = {};
  const name = v.name;
  if (name.trim() === "" || [...name].length > MAX_NAME_CHARS || /\p{Cc}/u.test(name)) p["/name"] = em.problemName();
  if (v.tasks.length === 0) p["/definition/tasks"] = em.problemNoTask();
  if (v.tasks.length > MAX_TASKS) p["/definition/tasks"] = em.problemTooManyTasks({ max: MAX_TASKS });
  const seen = new Set<string>();
  v.tasks.forEach((t, i) => {
    const at = `/definition/tasks/${i}`;
    const key = t.key.trim();
    if (!KEY.test(key)) p[`${at}/key`] = em.problemKey();
    else if (seen.has(key)) p[`${at}/key`] = em.problemKeyTaken();
    seen.add(key);
    const retries = whole(t.retries, 0);
    if (retries === undefined || retries > MAX_RETRIES) p[`${at}/retries`] = em.problemRetries({ max: MAX_RETRIES });
    if (t.backoff.trim() !== "" && whole(t.backoff, 0) === undefined)
      p[`${at}/retry_backoff_seconds`] = em.problemWhole();
    if (t.timeoutMin.trim() !== "" && seconds(t.timeoutMin) === undefined)
      p[`${at}/timeout_seconds`] = em.problemMinutes();
    else if (t.kind === "dbt" && (seconds(t.timeoutMin) ?? 0) > MAX_DBT_MINUTES * 60)
      p[`${at}/timeout_seconds`] = em.formDbtTimeLimitHelp({ max: MAX_DBT_MINUTES });
    if (t.kind === "dbt") {
      if (!DBT_PROJECT.test(t.dbt.project.trim())) p[`${at}/dbt/project`] = em.problemDbtProject();
      if (t.dbt.target_schema.trim() === "") p[`${at}/dbt/target_schema`] = em.problemDbtSchema();
      if (dbtVars(t.dbt.vars) === null) p[`${at}/dbt/vars`] = em.problemDbtVars();
    }
    if (t.kind === "sql" && t.statements.every((s) => s.trim() === "")) p[`${at}/statements`] = em.problemStatements();
    if (t.kind === "python" && t.file.trim() === "") p[`${at}/file`] = em.problemFile();
    if (t.kind === "condition" && t.expression.trim() === "") p[`${at}/expression`] = em.problemExpression();
    if (t.kind === "run_job" && t.job.trim() === "") p[`${at}/job`] = em.problemJob();
  });
  v.tasks.forEach((t, i) => {
    t.after.forEach((up, j) => {
      const at = `/definition/tasks/${i}/after/${j}`;
      if (!seen.has(up)) p[at] = em.problemAfterUnknown();
      else if (up === t.key.trim()) p[at] = em.problemAfterSelf();
    });
  });
  if (v.triggers.length > MAX_TRIGGERS) p["/definition/triggers"] = em.problemTooManyTriggers({ max: MAX_TRIGGERS });
  if (!COMPUTE.test(definitionOf(v).compute ?? "auto")) p["/definition/compute"] = em.problemCompute();
  v.triggers.forEach((t, i) => {
    if (t.expression.trim() === "") p[`/definition/triggers/${i}/expression`] = em.problemCronEmpty();
  });
  v.parameters.forEach((q, i) => {
    const name = q.name.trim();
    if (name === "") p[`/definition/parameters/${i}`] = em.problemParameterName();
    else if (v.parameters.findIndex((o) => o.name.trim() === name) < i)
      p[`/definition/parameters/${i}`] = em.problemParameterTaken();
  });
  if (v.timeoutMin.trim() !== "" && seconds(v.timeoutMin) === undefined)
    p["/definition/timeout_seconds"] = em.problemMinutes();
  if (Object.keys(p).length === 0) {
    const i = firstInCycle(v.tasks);
    if (i !== undefined) p[`/definition/tasks/${i}/after`] = em.problemCycle();
  }
  return p;
}

/** The server's field problems by pointer (`details` of `invalid_request`); `name` reads as `/name`. */
export function serverProblems(details: unknown): Problems {
  const p: Problems = {};
  if (!Array.isArray(details)) return p;
  for (const d of details) {
    if (typeof d !== "object" || d === null) continue;
    const { field, problem } = d as { field?: unknown; problem?: unknown };
    if (typeof field !== "string" || typeof problem !== "string") continue;
    p[field.startsWith("/") ? field : `/${field}`] = problem;
  }
  return p;
}

/** The problems at a pointer and below it, for a field that stands for a list (`/definition/tasks/0/after`). */
export function problemsUnder(p: Problems, pointer: string): string[] {
  return Object.entries(p)
    .filter(([k]) => k === pointer || k.startsWith(`${pointer}/`))
    .map(([, v]) => v);
}

/** The problems the form has no field for, by pointer: they are shown as text above the form, so that a refusal
 * this page does not know is still read. A field that a task's other type has is not on the form either. */
export function unclaimed(p: Problems, v: JobFormValues): [pointer: string, problem: string][] {
  const own = new Set(
    ["tasks", "triggers", "compute", "timeout_seconds"].map((f) => `/definition/${f}`).concat("/name"),
  );
  const lists: string[] = [];
  v.tasks.forEach((t, i) => {
    const at = `/definition/tasks/${i}`;
    for (const f of ["key", "kind", "retries", "retry_backoff_seconds", "timeout_seconds"]) own.add(`${at}/${f}`);
    lists.push(`${at}/after`);
    if (t.kind === "sql") lists.push(`${at}/statements`);
    else if (t.kind === "dbt") for (const f of Object.keys(t.dbt)) own.add(`${at}/dbt/${f}`);
    else if (t.kind !== "for_each" && t.kind !== "ingest" && t.kind !== "container")
      own.add(`${at}/${t.kind === "python" ? "file" : t.kind === "condition" ? "expression" : "job"}`);
  });
  v.triggers.forEach((_, i) => {
    for (const f of ["expression", "time_zone"]) own.add(`/definition/triggers/${i}/${f}`);
  });
  v.parameters.forEach((_, i) => own.add(`/definition/parameters/${i}`));
  return Object.entries(p).filter(([k]) => !own.has(k) && !lists.some((l) => k === l || k.startsWith(`${l}/`)));
}

/** The keys other tasks may follow from task `i`: every other task's key, as typed. */
export function afterChoices(v: JobFormValues, i: number): string[] {
  return v.tasks.flatMap((t, j) => (j !== i && KEY.test(t.key.trim()) ? [t.key.trim()] : []));
}

/**
 * Lets the `after` lists follow renamed keys. A task whose key another task has too (or whose new key is still the
 * one by which another is known) keeps its old place in the lists until that is corrected, so a typing mistake never
 * moves a dependency to another task. All renames apply at once: two tasks may swap their keys.
 */
export function settleKeys(v: JobFormValues): void {
  const key = (t: TaskValues) => t.key.trim();
  let moved = v.tasks.filter((t) => key(t) !== t.known && KEY.test(key(t)));
  for (;;) {
    const free = moved.filter(
      (t) => !v.tasks.some((o) => o !== t && (key(o) === key(t) || (o.known === key(t) && !moved.includes(o)))),
    );
    if (free.length === moved.length) break;
    moved = free;
  }
  const to = new Map(moved.map((t) => [t.known, key(t)]));
  for (const t of v.tasks) {
    t.after = t.after.map((k) => to.get(k) ?? k);
    if (t.when) t.when = Object.fromEntries(Object.entries(t.when).map(([k, on]) => [to.get(k) ?? k, on]));
  }
  for (const t of moved) t.known = key(t);
}

/** Removes task `i` and the key it is known by from every `after` list. */
export function removeTask(v: JobFormValues, i: number): void {
  const [gone] = v.tasks.splice(i, 1);
  for (const t of v.tasks) t.after = t.after.filter((k) => k !== gone?.known);
  settleKeys(v);
}
