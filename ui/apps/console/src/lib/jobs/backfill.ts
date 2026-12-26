// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job's backfills: the dates a person picks as the range the server takes, what a backfill would start, and how far
// one has come.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { LIVE_POLL_MS } from "#lib/queries/started.ts";
import { jobKeys } from "./keys.ts";
import { runStateView, type Job, type Run } from "./model.ts";
import { dateIn, dayStart } from "./schedule.ts";

export type Backfill = components["schemas"]["Backfill"];
export type BackfillPlan = components["schemas"]["BackfillPlan"];

const DAY_MS = 86_400_000;
export const MAX_AT_ONCE = 50;
/** How many of a backfill's runs its progress lists; the Runs tab has them all. */
const ROWS = 20;

/** One run an hour, a day or a week, as the server's `step`. */
export const STEPS = { hour: "1h", day: "1d", week: "7d" } as const;
export type Every = keyof typeof STEPS;

/** The zone the server counts a job's days in: its first cron trigger's, else UTC. */
export const zoneOf = (job: Job): string => job.definition.triggers?.find((t) => t.kind === "cron")?.time_zone ?? "UTC";

const dateText = (day: number) => new Date(day).toISOString().slice(0, 10);
const instant = (t: number) => new Date(t).toISOString().replace(".000Z", "Z");

/** The range the dialog opens with: the seven days that ended yesterday in `zone`. */
export function lastWeek(now: number, zone: string): { from: string; to: string } {
  const today = dateIn(now, zone);
  return { from: dateText(today - 7 * DAY_MS), to: dateText(today - DAY_MS) };
}

export type Typed = { from: string; to: string; every: Every; atOnce: number | null | undefined; skip: boolean };
export type Ask = { start: string; end: string; step: string; max_concurrency: number; skip_succeeded: boolean };

/** What is wrong with the typed values, by field; nothing when they can be sent. */
export function problemsOf(t: Typed): { dates?: "missing" | "order"; atOnce?: true } {
  const from = Date.parse(t.from);
  const to = Date.parse(t.to);
  const dates = Number.isNaN(from) || Number.isNaN(to) ? "missing" : to < from ? "order" : undefined;
  const n = t.atOnce;
  const whole = typeof n === "number" && Number.isInteger(n) && n >= 1 && n <= MAX_AT_ONCE;
  return { ...(dates ? { dates } : {}), ...(whole ? {} : { atOnce: true as const }) };
}

/** The request for typed values without a problem: both dates are included, and the server's `end` is not, so it is
 * the start of the day after the last one, in the job's zone. */
export function askOf(t: Typed, zone: string): Ask | undefined {
  const problems = problemsOf(t);
  if (problems.dates || problems.atOnce) return undefined;
  return {
    start: instant(dayStart(Date.parse(t.from), zone)),
    end: instant(dayStart(Date.parse(t.to) + DAY_MS, zone)),
    step: STEPS[t.every],
    max_concurrency: t.atOnce ?? 1,
    skip_succeeded: t.skip,
  };
}

/** Comments and quoted text, in one pattern so that a `--` in a string, or a quote in a comment, starts neither. */
const NOT_CODE = /--[^\n]*|\/\*[\s\S]*?\*\/|'(?:\\[\s\S]|[^'\\])*'|"(?:\\[\s\S]|[^"\\])*"|`[^`]*`/g;
/** The tasks that add rows with `INSERT INTO`: a day that runs twice has its rows twice. `INSERT OVERWRITE` and
 * `INSERT INTO … REPLACE WHERE` do not. A Python task's writes cannot be seen here. */
export const appendingTasks = (job: Job): string[] =>
  job.definition.tasks
    .filter((t) =>
      t.statements?.some((s) => {
        const sql = s.replace(NOT_CODE, " ");
        return /\binsert\s+into\b/i.test(sql) && !/\breplace\s+(where|using|on)\b/i.test(sql);
      }),
    )
    .map((t) => t.key);

/** Whether a backfill still has runs to start or to finish. */
export const isOpen = (b: Backfill): boolean => ["creating", "running", "stopping"].includes(b.state);

/** A backfill's runs: how many are over, and how many there are. */
export function progressOf(b: Backfill): { over: number; total: number } {
  const over = b.runs.succeeded + b.runs.failed + b.runs.cancelled;
  return { over, total: over + b.runs.queued + b.runs.running };
}

/** How long the rest may take at the pace so far; unknown until a run has finished. */
export function timeLeft(b: Backfill, now: number): number | undefined {
  const ran = b.runs.succeeded + b.runs.failed;
  const rest = b.runs.queued + b.runs.running;
  if (b.state !== "running" || !b.started_at || ran === 0 || rest === 0) return undefined;
  return (Math.max(0, now - Date.parse(b.started_at)) / ran) * rest;
}

/** Failed runs first, then the ones that run, then the rest, each in the order given; a run read twice once. */
export function orderRuns(runs: readonly Run[]): Run[] {
  const rank = (r: Run) => {
    const v = runStateView(r.state);
    return v.tone === "err" ? 0 : v.busy && v.state !== "queued" ? 1 : 2;
  };
  const once = [...new Map(runs.map((r) => [r.id, r])).values()];
  return once.sort((a, b) => rank(a) - rank(b)).slice(0, ROWS);
}

/** A step's start as its day in the backfill's zone, with the time when a day holds more than one step. */
export function stepText(iso: string, step: string, zone: string, locale?: string): string {
  return new Intl.DateTimeFormat(locale, {
    timeZone: zone,
    day: "numeric",
    month: "short",
    year: "numeric",
    ...(step.endsWith("d") ? {} : { hour: "2-digit", minute: "2-digit" }),
  }).format(Date.parse(iso));
}

/** The first and the last day of a backfill, both included. */
export const rangeOf = (b: Backfill, locale?: string): { from: string; to: string } => ({
  from: stepText(b.start, "1d", b.time_zone, locale),
  to: stepText(new Date(Date.parse(b.end) - 1).toISOString(), "1d", b.time_zone, locale),
});

/** What the backfill would start (`dry_run`): asked for every change, and never from an earlier answer. */
export const planQuery = (ws: string, job: string, ask: Ask | undefined, enabled: boolean) => ({
  queryKey: jobKeys.backfillPlan(ws, job, ask),
  queryFn: async (): Promise<BackfillPlan> => {
    if (!ask) throw new Error("a plan needs a range");
    const answer = await api.POST("/api/v1/w/{ws}/jobs/{job}:backfill", {
      params: { path: { ws, job } },
      body: { ...ask, dry_run: true },
    });
    return body(answer) as BackfillPlan;
  },
  enabled: enabled && ask !== undefined,
  retry: false,
  staleTime: 0,
  gcTime: 0,
});

/** The job's newest backfills, read again while one of them is open. */
export const backfillsQuery = (ws: string, job: string) => ({
  queryKey: jobKeys.backfills(ws, job),
  queryFn: async (): Promise<Backfill[]> =>
    body(
      await api.GET("/api/v1/w/{ws}/jobs/{job}/backfills", {
        params: { path: { ws, job }, query: { page_size: 100 } },
      }),
    ).items,
  refetchInterval: (q: { state: { data?: Backfill[] } }) => (q.state.data?.some(isOpen) ? LIVE_POLL_MS : false),
});

/** The runs a backfill's progress lists: the failed and the running ones are asked for on their own, since a page of
 * the newest may hold none of them. */
export const backfillRunsQuery = (ws: string, backfill: string, live: boolean) => ({
  queryKey: jobKeys.backfillRuns(ws, backfill),
  queryFn: async (): Promise<Run[]> => {
    const read = async (state?: string) =>
      body(
        await api.GET("/api/v1/w/{ws}/runs", {
          params: { path: { ws }, query: { backfill, page_size: ROWS, ...(state ? { state } : {}) } },
        }),
      ).items;
    return orderRuns((await Promise.all([read("failed"), read("timed_out"), read("running"), read()])).flat());
  },
  refetchInterval: live ? LIVE_POLL_MS : (false as const),
});
