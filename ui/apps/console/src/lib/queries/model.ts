// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Queries page's model: the filters and their address (U4, every filter is in the URL so a link in chat opens
// the same list), the two reads (the live block and the finished list) and the words for a state and a source.
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/queries.ts";

/** One query as the server answers it (`GET …/queries`). */
export type QueryRecord = components["schemas"]["QueryRecord"];
export type QueryState = "queued" | "running" | "finished" | "failed" | "cancelled";
export type QuerySource = "sql_editor" | "notebook" | "job_run" | "bi_tool" | "agent" | "other";

/**
 * A row of the page, made from a record by {@link summaryOf}: `id` is the engine's id, `key` the server's query key
 * (compute, session, id as one text), `compute` the compute's name when the page knows it.
 */
export type QuerySummary = {
  id: string;
  key: string;
  compute: string;
  compute_id: string;
  session: string;
  state: string;
  text: string;
  source: QuerySource;
  source_name: string | null;
  person: string;
  mine: boolean;
  /** The compute itself reported it: nothing of it is checked by the platform. */
  reported: boolean;
  /** The text is kept from the caller, who may not manage the compute that reported it. */
  text_hidden: boolean;
  submitted_at: string | null;
  started_at: string | null;
  ended_at: string | null;
  wall_ms: number | null;
  rows: number | null;
  bytes_read: number | null;
  error_class: string | null;
  /**
   * The statement to cancel it by (`POST …/statements/{statement}:cancel`): set only for a live query the caller's
   * own statement runs, and not an agent's: the route answers the statement's owner alone and only a console
   * statement (others' and an MCP one are not found). A live row has no client tags, so a console statement's
   * query reads `other` there.
   */
  cancel_by: string | null;
};

const SOURCE_SET: readonly string[] = ["sql_editor", "notebook", "job_run", "bi_tool", "agent", "other"];
const ms = (ns: number | null | undefined) => (ns == null ? null : Math.round(ns / 1_000_000));

/**
 * A record as a row: the compute by its name (`computeName`, from the computes list; the record's own name once
 * it ended; else its id), the person by name, `mine` when the caller is the principal or the actor, `cancel_by` the
 * statement of a live query the caller runs (the principal, not an actor for them).
 */
export function summaryOf(
  r: QueryRecord,
  me: string | undefined,
  computeName: (id: string) => string | undefined,
): QuerySummary {
  return {
    id: r.query_id,
    key: r.id,
    compute: computeName(r.compute_id) ?? r.compute_name ?? r.compute_id,
    compute_id: r.compute_id,
    session: r.session_id,
    state: r.state,
    text: r.statement_text ?? "",
    source: (SOURCE_SET.includes(r.source) ? r.source : "other") as QuerySource,
    source_name: r.actor_name ?? null,
    person: r.principal_name ?? r.principal_id ?? "",
    reported: r.reported_by === "compute",
    text_hidden: r.statement_hidden,
    mine: me !== undefined && (r.principal_id === me || r.actor_id === me),
    submitted_at: r.submitted_at ?? null,
    started_at: r.started_at ?? null,
    ended_at: r.ended_at ?? null,
    wall_ms: ms(r.wall_ns),
    rows: r.rows_read ?? null,
    bytes_read: r.bytes_scanned ?? null,
    error_class: r.error_class ?? null,
    cancel_by:
      r.phase === "live" && r.source !== "agent" && me !== undefined && r.principal_id === me && r.statement_id
        ? r.statement_id
        : null,
  };
}

export const LIVE_STATES = ["queued", "running"] as const satisfies readonly QueryState[];
export const FINISHED_STATES = ["finished", "failed", "cancelled"] as const satisfies readonly QueryState[];
export const STATES: readonly QueryState[] = [...LIVE_STATES, ...FINISHED_STATES];
/** The Source filter's choices: `other` is a row's word, never a filter. */
export const SOURCES = [
  "sql_editor",
  "notebook",
  "job_run",
  "bi_tool",
  "agent",
] as const satisfies readonly QuerySource[];
/** Who wrote the record: the platform, or the compute itself. */
export const REPORTERS = ["platform", "compute"] as const;
export const TIMES = ["1h", "24h", "7d", "30d"] as const;
export type TimeWindow = (typeof TIMES)[number];

const WINDOW_MS: Record<TimeWindow, number> = {
  "1h": 3_600_000,
  "24h": 86_400_000,
  "7d": 7 * 86_400_000,
  "30d": 30 * 86_400_000,
};

/** The live block reads again this often while the page is visible (no `query.state` event in phase 1). */
export const LIVE_POLL_MS = 5_000;

export type Filters = {
  person: "me" | "everyone";
  status: QueryState | "";
  compute: string;
  source: (typeof SOURCES)[number] | "";
  reported: (typeof REPORTERS)[number] | "";
  time: TimeWindow;
};

export const DEFAULT_FILTERS: Readonly<Filters> = {
  person: "me",
  status: "",
  compute: "",
  source: "",
  reported: "",
  time: "24h",
};

const pick = <T extends string>(value: string | null, allowed: readonly T[], fallback: T): T =>
  allowed.includes(value as T) ? (value as T) : fallback;

/** The filters an address holds; "everyone" only for a person with Monitor somewhere, an unknown value its default. */
export function parseFilters(params: Pick<URLSearchParams, "get">, canEveryone: boolean): Filters {
  return {
    person: canEveryone && params.get("person") === "everyone" ? "everyone" : "me",
    status: pick(params.get("status"), STATES, ""),
    compute: params.get("compute") ?? "",
    source: pick(params.get("source"), SOURCES, ""),
    reported: pick(params.get("reported"), REPORTERS, ""),
    time: pick(params.get("time"), TIMES, "24h"),
  };
}

/** The address's query for `f` (`?status=failed&compute=etl-m`): only what differs from the defaults. */
export function filterSearch(f: Filters): string {
  const p = new URLSearchParams();
  for (const k of ["person", "status", "compute", "source", "reported", "time"] as const)
    if (f[k] !== DEFAULT_FILTERS[k]) p.set(k, f[k]);
  const s = p.toString();
  return s ? `?${s}` : "";
}

type ListParams = {
  person?: string;
  status?: QueryState;
  compute?: string;
  source?: QuerySource;
  reported_by?: (typeof REPORTERS)[number];
  from?: string;
};

/** Who and where, as ids: the caller's principal id ("me") and the address's compute (a name) as its id. */
export type FilterIds = { me: string | undefined; compute: string | undefined };

/**
 * The server takes one state or none (both phases); a state of the other phase is not asked for. A record a compute
 * reported names no person the platform knows, so the person is not asked for with it.
 */
function common(f: Filters, ids: FilterIds, states: readonly QueryState[]): ListParams {
  return {
    ...(f.person === "me" && ids.me && f.reported !== "compute" ? { person: ids.me } : {}),
    ...(f.status && states.includes(f.status) ? { status: f.status } : {}),
    ...(f.compute ? { compute: ids.compute ?? f.compute } : {}),
    ...(f.source ? { source: f.source } : {}),
    ...(f.reported ? { reported_by: f.reported } : {}),
  };
}

export const showsLive = (f: Filters) => f.status === "" || (LIVE_STATES as readonly string[]).includes(f.status);
export const showsFinished = (f: Filters) =>
  f.status === "" || (FINISHED_STATES as readonly string[]).includes(f.status);

/** The live block: whatever is queued or running now, however long ago it was submitted. */
export const liveParams = (f: Filters, ids: FilterIds): ListParams => common(f, ids, LIVE_STATES);

/** The finished list: the ended states that ended within the time window (the server bounds `ended_at`). */
export const finishedParams = (f: Filters, ids: FilterIds, now: number): ListParams => ({
  ...common(f, ids, FINISHED_STATES),
  from: new Date(now - WINDOW_MS[f.time]).toISOString(),
});

/** A query's key (compute, session, id) as the server's one text: the engine's id alone may repeat across sessions. */
export const rowKey = (r: Pick<QuerySummary, "key">): string => r.key;

/** A list answer with no `status` holds both phases (live first): each block keeps its own. */
export const inPhase = (items: readonly QueryRecord[], phase: QueryRecord["phase"]): QueryRecord[] =>
  items.filter((r) => r.phase === phase);

/** Whether a query in the earlier live answer is gone from the later one: it ended, so the finished list is stale. */
export function ended(before: ReadonlySet<string>, after: ReadonlySet<string>): boolean {
  for (const key of before) if (!after.has(key)) return true;
  return false;
}

/** One row per query key: a query that ended between two reads (or two pages) is in both. */
export function dedupe<T extends Pick<QuerySummary, "key">>(rows: readonly T[]): T[] {
  const seen = new Set<string>();
  return rows.filter((r) => {
    const key = rowKey(r);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

/** The first line of the text that holds anything, a leading comment included (it is often the query's name). */
export function firstLine(text: string): string {
  return (
    text
      .split("\n")
      .map((l) => l.trim())
      .find((l) => l !== "") ?? ""
  );
}

/** The longest query text a list shows: it wraps there, and the query's own page has all of it. */
const LIST_TEXT = 120;

/** `firstLine`, cut for a list. */
export function listText(text: string): string {
  const line = [...firstLine(text)];
  return line.length > LIST_TEXT ? `${line.slice(0, LIST_TEXT - 1).join("")}…` : line.join("");
}

const STATE_VIEW: Record<QueryState, () => { word: string; tone: Tone }> = {
  queued: () => ({ word: m.stateQueued(), tone: "info" }),
  running: () => ({ word: m.stateRunning(), tone: "info" }),
  finished: () => ({ word: m.stateSucceeded(), tone: "ok" }),
  failed: () => ({ word: m.stateFailed(), tone: "err" }),
  cancelled: () => ({ word: m.stateCancelled(), tone: "plain" }),
};

/** A state's word and badge tone; a state this console does not know is shown as the server's word. */
export function stateView(state: string): { word: string; tone: Tone } {
  const view = STATE_VIEW[state as QueryState] as (() => { word: string; tone: Tone }) | undefined;
  return view ? view() : { word: state, tone: "plain" };
}

const SOURCE_WORD: Record<QuerySource, () => string> = {
  sql_editor: m.sourceSqlEditor,
  notebook: m.sourceNotebook,
  job_run: m.sourceJobRun,
  bi_tool: m.sourceBiTool,
  agent: m.sourceAgent,
  other: m.sourceOther,
};

/** `Job run nightly-stats #212`, `BI tool JDBC`: the source in words, its name after it. */
export function sourceText(source: QuerySource, name?: string | null): string {
  const word = sourceWord(source);
  return name ? m.sourceNamed({ source: word, name }) : word;
}

export function sourceWord(source: QuerySource): string {
  return SOURCE_WORD[source]();
}

const TIME_WORD: Record<TimeWindow, () => string> = {
  "1h": m.timeHour,
  "24h": m.timeDay,
  "7d": m.timeWeek,
  "30d": m.timeMonth,
};

export function timeWord(t: TimeWindow): string {
  return TIME_WORD[t]();
}

/** `UTC+01:00`: the zone the page's times are in, from the browser. */
export function zoneText(at: number): string {
  const minutes = -new Date(at).getTimezoneOffset();
  const sign = minutes < 0 ? "-" : "+";
  const abs = Math.abs(minutes);
  const hh = String(Math.floor(abs / 60)).padStart(2, "0");
  const mm = String(abs % 60).padStart(2, "0");
  return `UTC${sign}${hh}:${mm}`;
}

const WINDOW_WORD: Record<TimeWindow, () => string> = {
  "1h": m.windowHour,
  "24h": m.windowDay,
  "7d": m.windowWeek,
  "30d": m.windowMonth,
};

/** `last 24 hours`: the window in the list's foot line. */
export function windowWord(t: TimeWindow): string {
  return WINDOW_WORD[t]();
}

/** When it started: the clock for today, the date and the clock for an earlier day (the window reaches 30 days). */
export function startedText(iso: string, now: number, locale?: string): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "";
  const sameDay = new Date(t).toDateString() === new Date(now).toDateString();
  const opts: Intl.DateTimeFormatOptions = sameDay
    ? { hour: "2-digit", minute: "2-digit", second: "2-digit" }
    : { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" };
  return new Intl.DateTimeFormat(locale, opts).format(t);
}

/** What a list's action could not do. */
export type Notice = { title: string; error?: unknown };
