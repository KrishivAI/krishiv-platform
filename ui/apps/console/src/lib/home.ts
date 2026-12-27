// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home's data: what needs the caller first (their firing alerts and failed runs), what they last worked on (served
// `GET …/home`) and what runs now. Home's answer knows a query or a run by its id alone, so the query and run lists give
// the names and the pages' addresses.
import type { AlertObject } from "#lib/alerts/document.ts";
import { readAlert } from "#lib/alerts/document.ts";
import { alertView } from "#lib/alerts/state.ts";
import { conditionText } from "#lib/alerts/text.ts";
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/onboarding.ts";
import { runStateView, type Run } from "#lib/jobs/model.ts";
import { stateView, type QueryRecord } from "#lib/queries/model.ts";
import { listText } from "#lib/queries/words.ts";

export type HomeBody = components["schemas"]["HomeBody"];
export type RecentItem = components["schemas"]["RecentItem"];

/** The rows a panel of Home shows; the lists have the rest. */
export const ROWS_SHOWN = 5;
const RUNS_POLL_MS = 10_000;

export const homeQuery = (ws: string) => ({
  queryKey: ["w", ws, "home"],
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/home", { params: { path: { ws } } })),
  staleTime: 0,
});

/** The caller's newest queries, for the names of the recent ones. */
export const ownQueriesQuery = (ws: string, me: string | undefined, enabled: boolean) => ({
  // Under `query`, so a `query.state` event refreshes them (keys in query.ts).
  queryKey: ["w", ws, "query", "home", me ?? ""],
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/queries", {
        params: { path: { ws }, query: { person: me ?? "", page_size: 50 } },
      }),
    ).items,
  enabled: enabled && me !== undefined,
  staleTime: 0,
});

/** The workspace's newest runs in one state. */
export const homeRunsQuery = (ws: string, state: "running" | "failed", enabled: boolean) => ({
  // Under `run`, so a `run.state` event refreshes them.
  queryKey: ["w", ws, "run", "list", "home", state],
  queryFn: async (): Promise<Run[]> =>
    body(await api.GET("/api/v1/w/{ws}/runs", { params: { path: { ws }, query: { state, page_size: 50 } } })).items,
  enabled,
  staleTime: 0,
  refetchInterval: state === "running" ? RUNS_POLL_MS : (false as const),
});

const STEPS: readonly [Intl.RelativeTimeFormatUnit, number][] = [
  ["day", 86_400_000],
  ["hour", 3_600_000],
  ["minute", 60_000],
];

/** `10 minutes ago`, `yesterday`; under a minute `now`. */
export function agoText(iso: string, now: number, locale?: string): string {
  const past = Math.max(0, now - Date.parse(iso));
  if (!Number.isFinite(past)) return "";
  const format = new Intl.RelativeTimeFormat(locale, { numeric: "auto" });
  const [unit, size] = STEPS.find(([, ms]) => past >= ms) ?? (["second", Infinity] as const);
  // `-0` would read "in 0 seconds" where a language has no word for now.
  return format.format(-Math.floor(past / size) || 0, unit);
}

export type Target =
  { kind: "alert"; alert: string } | { kind: "run"; job: string; run: string } | { kind: "query"; query: string };

/** A row of "Needs attention". `target` is absent when the lists do not know the item's page. */
export type AttentionRow = {
  id: string;
  what: string;
  word: string;
  tone: Tone;
  why: string;
  at: string;
  target?: Target;
};

const runTarget = (run: Run): Target => ({ kind: "run", job: run.job_id, run: run.id });

/** The caller's firing alerts, then the failed runs of their jobs, each newest first. */
export function attentionRows(
  alerts: readonly AlertObject[],
  failed: readonly RecentItem[],
  runs: readonly Run[],
  locale?: string,
): AttentionRow[] {
  const firing = alerts
    .filter((a) => a.enabled && a.state === "triggered")
    .map((a): AttentionRow => {
      const { condition } = readAlert(a.document);
      return {
        id: a.id,
        what: m.homeAlert({ name: a.name }),
        ...alertView(a),
        why: condition ? conditionText(condition, locale) : "",
        at: a.state_since,
        target: { kind: "alert", alert: a.id },
      };
    })
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  return [
    ...firing,
    ...failed.map((item): AttentionRow => {
      const run = runs.find((r) => r.id === item.id);
      const { word, tone } = runStateView(item.state);
      return {
        id: item.id,
        what: run ? m.homeRun({ job: run.job_name }) : m.homeKindRun(),
        word,
        tone,
        why: "",
        at: item.at,
        ...(run && { target: runTarget(run) }),
      };
    }),
  ];
}

const KIND: Record<RecentItem["kind"], () => string> = {
  query: m.homeKindQuery,
  notebook: m.homeKindNotebook,
  run: m.homeKindRun,
};

/** A row of "Continue". The kind stands in for a name the lists do not know. */
export type RecentRow = { id: string; title: string; kind: string; at: string; target?: Target };

export function recentRow(item: RecentItem, queries: readonly QueryRecord[]): RecentRow {
  const record = item.kind === "query" ? queries.find((q) => q.statement_id === item.id) : undefined;
  const kind = (KIND[item.kind] as (() => string) | undefined)?.() ?? item.kind;
  const name = listText(record?.statement_text ?? "");
  return {
    id: item.id,
    title: name || kind,
    kind,
    at: item.at,
    ...(record && { target: { kind: "query" as const, query: record.id } }),
  };
}

/** A row of "Running now"; `since` is absent until it starts. */
export type RunningRow = {
  id: string;
  title: string;
  word: string;
  tone: Tone;
  on: string;
  since?: string;
  target: Target;
};

/** The runs that run, then the caller's queries that do not belong to one of them. */
export function runningRows(queries: readonly QueryRecord[], runs: readonly Run[]): RunningRow[] {
  const shown = new Set(runs.map((r) => r.id));
  return [
    ...runs.map((run): RunningRow => {
      const { word, tone } = runStateView(run.state);
      return {
        id: run.id,
        title: run.job_name,
        word,
        tone,
        on: "",
        ...(run.started_at && { since: run.started_at }),
        target: runTarget(run),
      };
    }),
    ...queries
      .filter((q) => !q.job_run_id || !shown.has(q.job_run_id))
      .map((q): RunningRow => {
        const { word, tone } = stateView(q.state);
        return {
          id: q.id,
          title: listText(q.statement_text ?? "") || m.homeKindQuery(),
          word,
          tone,
          on: q.compute_name ?? "",
          ...(q.started_at && { since: q.started_at }),
          target: { kind: "query", query: q.id },
        };
      }),
  ];
}

/** Whether a first step is known to be done. The server does not see every way to do one, so no step is ever "to do". */
export const stepDone = (home: HomeBody | undefined, step: string): boolean =>
  home?.first_steps.steps.some((s) => s.step === step && s.at != null) ?? false;
