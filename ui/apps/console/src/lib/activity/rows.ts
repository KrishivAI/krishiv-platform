// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What Activity lists: queries, runs, alerts and requests, each as a row of the same shape, then put into the page's
// sections. A row says only what its list answer holds; what a query returned, for one, is in no answer.
import { nameOf } from "#lib/access/name.ts";
import type { AlertObject, Condition } from "#lib/alerts/document.ts";
import { readAlert } from "#lib/alerts/document.ts";
import { testText } from "#lib/alerts/text.ts";
import {
  operationWords,
  plainText,
  stateAt,
  stateView as proposalState,
  whoText,
  type Proposal,
} from "#lib/approvals/model.ts";
import { capital } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/activity-rows.ts";
import { runStateView, runTook, type Run } from "#lib/jobs/model.ts";
import { clock, dayText, daysFrom, longText } from "#lib/jobs/when.ts";
import type { QuerySource, QuerySummary } from "#lib/queries/model.ts";
import { firstLine } from "#lib/queries/words.ts";
import type { AccessRequest } from "#lib/requests/queries.ts";
import { askedLevel, type Level } from "#lib/share/levels.ts";
import type { IconName } from "#lib/ui/icons.ts";

export const KINDS = ["query", "run", "alert", "request", "proposal", "table"] as const;
export type Kind = (typeof KINDS)[number];

export type Row = {
  kind: Kind;
  id: string;
  /** A run's job, whose page the run is under. */
  job?: string;
  /** Where the row leads, where its kind and id do not say it. */
  href?: string;
  /** It goes on now; `at` is then when it began. */
  now?: boolean;
  /** It waits for the answer of the person who reads. */
  waits?: boolean;
  /** An alert whose condition does not hold: it is listed under its own heading, not by its time. */
  quiet?: boolean;
  /** When it happened, for the order and the day; 0 when the answer has no time. */
  at: number;
  icon: IconName;
  tone?: "err" | "warn";
  name: string;
  line: string;
  /** Something went wrong: kept by "Only problems". */
  bad?: boolean;
  /** What "Find" looks through beside the name and the line. */
  words?: string;
};

export const rowKey = (r: Pick<Row, "kind" | "id">): string => `${r.kind}:${r.id}`;

const time = (iso: string | null | undefined): number => {
  const t = Date.parse(iso ?? "");
  return Number.isFinite(t) ? t : 0;
};

/** Who ran a query: the person who reads is "You", an agent is said to be one. */
export function queryWho(q: Pick<QuerySummary, "source" | "source_name" | "person" | "mine">): string {
  if (q.source === "agent" && (q.source_name || q.person)) return m.agent({ name: q.source_name || q.person });
  if (q.mine) return m.you();
  return q.person || m.noOne();
}

const IN: Partial<Record<QuerySource, (v: { who: string }) => string>> = {
  sql_editor: m.inSql,
  notebook: m.inNotebook,
  job_run: m.inJob,
  bi_tool: m.inTool,
};

function queryLine(q: QuerySummary, who: string, locale?: string): string {
  const took = q.wall_ms === null ? undefined : longText(q.wall_ms, locale);
  switch (q.state) {
    case "queued":
      return m.waitsToStart({ who });
    case "running":
      return IN[q.source]?.({ who }) ?? who;
    case "failed":
      return took ? m.failedAfter({ who, time: took }) : m.failed({ who });
    case "cancelled":
      return took ? m.stoppedAfter({ who, time: took }) : m.stopped({ who });
    default:
      return took ? m.took({ who, time: took }) : who;
  }
}

/** The shortest cut of a query's text: two lines on a phone. The whole text is one press away. */
const MOST = 60;
/** The longest text a row holds; the list cuts it to its own width. */
const HELD = 300;

/** The start of a long text, up to a space where one is near, and "…". */
export function startOf(text: string, most = MOST): string {
  const letters = Array.from(text);
  if (letters.length <= most) return text;
  const start = letters.slice(0, most - 1).join("");
  const space = start.lastIndexOf(" ");
  return `${(space > start.length / 2 ? start.slice(0, space) : start).trimEnd()}…`;
}

/** How many letters of a name fit on one line of a list this wide, and never fewer than two lines of a phone. */
export function lettersIn(width: number): number {
  // In a very wide list the line about a row stands in a column beside its name.
  const room = width >= 1500 ? width * 0.4 - 40 : width - 200;
  return Math.min(HELD, Math.max(MOST, Math.floor(room / 8.5)));
}

export function queryName(q: Pick<QuerySummary, "text" | "text_hidden">, most = MOST): string {
  // A text that begins with a comment is named by it.
  return q.text_hidden ? m.textHidden() : startOf(firstLine(q.text).replace(/^--\s*/, ""), most) || m.noText();
}

export function queryRow(q: QuerySummary, locale?: string): Row {
  const line = queryLine(q, queryWho(q), locale);
  const now = q.state === "queued" || q.state === "running";
  const bad = q.state === "failed";
  return {
    kind: "query",
    id: q.key,
    now,
    at: time(now ? (q.started_at ?? q.submitted_at) : (q.ended_at ?? q.started_at ?? q.submitted_at)),
    icon: bad ? "err" : "code",
    ...(bad ? { tone: "err" as const } : {}),
    name: queryName(q, HELD),
    // Nothing of such a record is checked by the platform, who ran it included.
    line: q.reported ? m.reported({ line }) : line,
    bad,
    words: `${q.text} ${q.person} ${q.source_name ?? ""} ${q.compute} ${q.query_tag ?? ""}`,
  };
}

function runLine(r: Run, locale?: string): string {
  const ms = r.ended_at ? runTook(r, 0) : undefined;
  const took = ms === undefined ? undefined : longText(ms, locale);
  const { state, word } = runStateView(r.state);
  switch (state) {
    case "queued":
    case "waiting":
      return m.runWaits();
    case "running":
      return m.runRunning();
    case "cancelling":
      return m.runStopping();
    case "succeeded":
      return took ? m.runFinishedIn({ time: took }) : m.runFinished();
    case "failed":
      return took ? m.runFailedAfter({ time: took }) : m.runFailed();
    case "timed_out":
      return took ? m.runTimedOutAfter({ time: took }) : m.runTimedOut();
    case "cancelled":
      return took ? m.runStoppedAfter({ time: took }) : m.runStopped();
    case "skipped":
      return m.runSkipped();
    default:
      return word;
  }
}

/**
 * A run that ended stands where it was queued, as in the server's pages, and its line says how long it took. By its end
 * it could belong above rows that are already listed while its page is not read yet.
 */
export function runRow(r: Run, locale?: string): Row {
  const { state, busy, tone } = runStateView(r.state);
  const bad = tone === "err";
  return {
    kind: "run",
    id: r.id,
    job: r.job_id,
    now: busy,
    at: time(busy ? (r.started_at ?? r.queued_at) : r.queued_at),
    icon: bad ? "err" : state === "succeeded" ? "check" : busy ? "jobs" : "minus",
    ...(bad ? { tone: "err" as const } : {}),
    name: r.job_name,
    line: runLine(r, locale),
    bad,
    words: r.actor ? nameOf({ id: r.actor.id, name: r.actor.name ?? undefined }) : "",
  };
}

/** What an alert tells about, to stand inside a sentence. */
export function whatHolds(c: Condition | null, locale?: string): string | undefined {
  if (!c) return undefined;
  if (c.type === "any_rows") return m.whatRows();
  const say = { first: m.whatFirst, min: m.whatMin, max: m.whatMax, sum: m.whatSum, avg: m.whatAvg }[c.reduce];
  return say({ column: c.column, test: testText(c, locale) });
}

function alertLine(a: AlertObject, locale?: string): string {
  if (!a.enabled) return m.alertOff();
  switch (a.state) {
    case "triggered": {
      const what = whatHolds(readAlert(a.document).condition, locale);
      return what ? m.alertTrue({ what }) : m.alertLimit();
    }
    case "error":
      return m.alertError();
    case "no_data":
      return m.alertNoData();
    case "pending":
      return m.alertPending();
    default:
      return m.alertOk();
  }
}

export const alertName = (a: Pick<AlertObject, "document" | "name">): string => readAlert(a.document).title || a.name;

export function alertRow(a: AlertObject, locale?: string): Row {
  // An alert that is off is not checked, so its last state says nothing about now.
  const bad = a.enabled && ["triggered", "error", "no_data"].includes(a.state);
  return {
    kind: "alert",
    id: a.id,
    quiet: !bad,
    at: time(a.state_since),
    icon: "bell",
    ...(bad ? { tone: "warn" as const } : {}),
    name: alertName(a),
    line: alertLine(a, locale),
    bad,
    words: `${a.name} ${a.created_by.name}`,
  };
}

const ASKS: Record<Level, (v: { who: string; name: string }) => string> = {
  view: m.asksRead,
  edit: m.asksChange,
  run: m.asksRun,
  use: m.asksUse,
  manage: m.asksManage,
};
const YOU_ASKED: Record<Level, (v: { name: string }) => string> = {
  view: m.youAskedRead,
  edit: m.youAskedChange,
  run: m.youAskedRun,
  use: m.youAskedUse,
  manage: m.youAskedManage,
};

/** How a request stands. */
export function requestStands(r: AccessRequest, me: string | undefined): string {
  const by = r.decided_by && r.decided_by.id !== me ? nameOf(r.decided_by) : undefined;
  switch (r.state) {
    case "open":
      return m.waitsForAnswer();
    case "approved":
      return by ? m.givenBy({ who: by }) : m.given();
    case "declined":
      return by ? m.declinedBy({ who: by }) : m.declined();
    default:
      return m.withdrawn();
  }
}

export function requestRow(r: AccessRequest, me: string | undefined): Row {
  const own = r.requester.id === me;
  const open = r.state === "open";
  const waits = open && !own;
  // Once approved, the verbs are those given, which may be others than those asked for.
  const level = r.state === "approved" ? undefined : askedLevel(r.object, r.verbs);
  const who = nameOf(r.requester);
  return {
    kind: "request",
    id: r.id,
    waits,
    at: time(r.created_at),
    icon: "users",
    name: own
      ? (level ? YOU_ASKED[level] : m.youAskedAccess)({ name: r.name })
      : (level ? ASKS[level] : m.asksAccess)({ who, name: r.name }),
    // The list says that it waits for the reader; the line says why the person asks.
    line: waits ? startOf(plainText(r.message).trim(), HELD) : requestStands(r, me),
    words: r.message,
  };
}

export function proposalRow(p: Proposal, now: number): Row {
  const state = stateAt(p, now);
  const waits = state === "open";
  const who = whoText(p.proposer);
  // The summary is the agent's own claim, so it stands in quotes, and what would really run stands under it.
  const summary = plainText(p.summary).trim();
  const what = operationWords(p.target);
  return {
    kind: "proposal",
    id: p.id,
    waits,
    at: time(p.created_at),
    icon: state === "failed" ? "err" : "users",
    ...(state === "failed" ? { tone: "err" as const } : {}),
    name: summary ? m.agentAsksTo({ who, summary }) : m.agentAsks({ who }),
    line: waits ? capital(what) : m.proposal({ state: proposalState(state).word, what }),
    bad: state === "failed",
    words: plainText(p.target),
  };
}

/** The rows a person looks for: every word they typed is in the row, whatever its case. */
export function find(rows: readonly Row[], typed: string, onlyProblems: boolean): Row[] {
  const words = typed.toLocaleLowerCase().split(/\s+/).filter(Boolean);
  return rows.filter((r) => {
    if (onlyProblems && !r.bad) return false;
    const all = `${r.name} ${r.line} ${r.words ?? ""}`.toLocaleLowerCase();
    return words.every((w) => all.includes(w));
  });
}

/** How far a run is within one pass: it only goes forward. Undefined for a state this console does not know. */
function stepOf(r: Run): number | undefined {
  const { state, busy } = runStateView(r.state);
  if (state === "unknown") return undefined;
  if (!busy) return 3;
  return state === "cancelling" ? 2 : state === "running" ? 1 : 0;
}

/** Whether `a` was read earlier in the run's life than `b`; a repair queues the run again, in a new pass. */
function isBehind(a: Run, b: Run): boolean {
  if (a.repair_pass !== b.repair_pass) return a.repair_pass < b.repair_pass;
  const [from, to] = [stepOf(a), stepOf(b)];
  return from !== undefined && to !== undefined && from < to;
}

/**
 * The runs of two reads, each once, as far as either read saw it: a list of several pages is as new as its last page
 * only. What the newer read says stands where that does not tell.
 */
export function runsOf(older: readonly Run[], newer: readonly Run[]): Run[] {
  const runs = new Map(older.map((r) => [r.id, r]));
  for (const r of newer) {
    const was = runs.get(r.id);
    if (!was || !isBehind(r, was)) runs.set(r.id, r);
  }
  return [...runs.values()];
}

/**
 * One read of the page: its rows, newest first, and whether the server has older ones. `to` is how far back it is read
 * where the rows do not tell: a run that goes on has the time it started, and the pages go by when it was queued.
 */
export type Source = { rows: readonly Row[]; more: boolean; to?: number };

/** How far back the pages of runs are read: 0 without one. */
export const queuedFrom = (paged: readonly Run[]): number =>
  paged.length > 0 ? Math.min(...paged.map((r) => time(r.queued_at))) : 0;

/**
 * How far back the page can show every source: the newest of the last rows of those that have more. Below it a row of
 * one source would stand where rows of another are not read yet. 0 when all is read. What goes on now, waits for the
 * person or is quiet has no place in time and counts only where a source has read nothing else: its next page can still
 * hold rows that are newer than those of the others.
 */
export function horizon(sources: readonly Source[]): number {
  return Math.max(
    0,
    ...sources
      .filter((s) => s.more)
      .map((s) => {
        if (s.to !== undefined) return s.to;
        const past = s.rows.filter(timed);
        const times = (past.length > 0 ? past : s.rows).map((r) => r.at);
        return times.length > 0 ? Math.min(...times) : 0;
      }),
  );
}

const timed = (r: Row): boolean => !r.now && !r.waits && !r.quiet;

export type Section = { id: string; kind: "waits" | "now" | "day" | "quiet"; /** Its day. */ at: number; rows: Row[] };

/**
 * The page's sections: what goes on now, today, the days before, and the alerts without a problem. What waits for the
 * person since today stands under today. Once something has waited since before today, all that waits comes first of
 * all, under one heading: nobody would find the old one, and the heading must not hold only a part.
 */
export function sectionsOf(rows: readonly Row[], now: number, from = 0): Section[] {
  const newest = (a: Row, b: Row) => b.at - a.at;
  const today = (r: Row) => daysFrom(now, r.at) >= 0;
  const all = rows.filter((r) => r.waits).sort(newest);
  const waits = all.every(today) ? [] : all;
  const going = rows.filter((r) => r.now).sort((a, b) => a.at - b.at);
  const quiet = rows.filter((r) => r.quiet).sort((a, b) => a.name.localeCompare(b.name));
  const days = new Map<number, Row[]>();
  for (const r of rows.filter((r) => (timed(r) && r.at >= from) || (r.waits && waits.length === 0)).sort(newest)) {
    const day = Math.min(0, daysFrom(now, r.at));
    days.set(day, [...(days.get(day) ?? []), r]);
  }
  const out: Section[] = [];
  if (waits.length > 0) out.push({ id: "waits", kind: "waits", at: 0, rows: waits });
  if (going.length > 0) out.push({ id: "now", kind: "now", at: now, rows: going });
  for (const [day, of] of days) out.push({ id: `day${day}`, kind: "day", at: of[0]?.at ?? 0, rows: of });
  if (quiet.length > 0) out.push({ id: "quiet", kind: "quiet", at: 0, rows: quiet });
  return out;
}

/** At the right of a row: how long it has gone on, else its time; with its day where the heading does not say it. */
export function endText(r: Row, now: number, locale?: string): string {
  if (r.quiet || r.at === 0) return "";
  if (r.now) return longText(Math.max(0, now - r.at), locale);
  if (r.waits && daysFrom(now, r.at) < 0) return dayText(r.at, now, locale, "short");
  return clock(r.at, locale);
}
