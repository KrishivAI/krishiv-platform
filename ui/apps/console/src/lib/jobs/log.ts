// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The log of one task attempt: its lines, and a reader that takes the pages first and then follows the attempt.
import { api, ApiError, body } from "#lib/api/client.ts";
import { events, type StreamEvent } from "#lib/api/stream.ts";
import type { components } from "#lib/api/schema.gen.ts";

type StoredLine = components["schemas"]["LogLine"];
export type LogPage = components["schemas"]["LogPage"];

export type LogEntry = {
  /** Where the next line starts: names the line in its log. */
  offset: number;
  level: "info" | "error";
  text: string;
  time?: string;
  /** The statement it is about, from 1. */
  statement?: number;
  sql?: string;
  queryId?: string;
  errorClass?: string;
};

/** Which log: one attempt of one task. */
export type LogOf = { ws: string; run: string; task: string; pass: number; attempt: number };

/** The lines kept on the page: the newest ones. */
export const KEPT = 5000;

/** A stored line as the page shows it. One that is not the JSON object it should be is shown as it is. */
export function logEntry({ offset, line }: StoredLine): LogEntry {
  let v: unknown;
  try {
    v = JSON.parse(line);
  } catch {
    v = undefined;
  }
  if (typeof v !== "object" || v === null) return { offset, level: "info", text: line };
  const o = v as Record<string, unknown>;
  if (typeof o.message !== "string") return { offset, level: "info", text: line };
  const text = (key: string) => (typeof o[key] === "string" ? o[key] : undefined);
  return {
    offset,
    level: o.level === "error" ? "error" : "info",
    text: o.message,
    time: text("time"),
    statement: typeof o.statement === "number" ? o.statement : undefined,
    sql: text("sql"),
    queryId: text("query_id"),
    errorClass: text("error_class"),
  };
}

/** `lines` with `more` after them, the oldest dropped past `KEPT`. A line that was already read is left out. */
export function withLines(lines: readonly LogEntry[], more: readonly LogEntry[]): LogEntry[] {
  const last = lines.at(-1)?.offset ?? -1;
  return [...lines, ...more.filter((l) => l.offset > last)].slice(-KEPT);
}

const query = (of: LogOf, after: number) => ({
  task: of.task,
  repair_pass: String(of.pass),
  attempt: String(of.attempt),
  after: String(after),
});

/** One page of a log. */
export const readPage = async (of: LogOf, after: number, signal?: AbortSignal): Promise<LogPage> =>
  body(
    await api.GET("/api/v1/w/{ws}/runs/{run}/logs", {
      params: { path: { ws: of.ws, run: of.run }, query: query(of, after) },
      signal: signal ?? null,
    }),
  );

const openStream = (of: LogOf, after: number, signal: AbortSignal): AsyncGenerator<StreamEvent[]> => {
  const search = new URLSearchParams({ ...query(of, after), follow: "true" });
  const path = `/api/v1/w/${encodeURIComponent(of.ws)}/runs/${encodeURIComponent(of.run)}/logs?${search}`;
  return events(path, { signal });
};

const wait = (ms: number, signal: AbortSignal) =>
  new Promise<void>((done) => {
    if (signal.aborted) return done();
    const timer = setTimeout(finish, ms);
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      done();
    }
    signal.addEventListener("abort", finish);
  });

/** What the reader tells: new lines, whether it is connected, and the end of the log. */
export type LogNews = { lines: LogEntry[] } | { connected: boolean } | { ended: true };

type Parts = { page: typeof readPage; stream: typeof openStream; wait: typeof wait };

/** An answer that another try does not change. */
const settled = (e: unknown) =>
  e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429;

/**
 * Reads a log from its start and follows it until the attempt has ended or `signal` ends it. After a lost connection,
 * and where the server has no stream left to give, it reads the pages on from the last line and tries the stream again.
 * Throws when the first page cannot be read, or on an answer that stays the same.
 */
export async function* followLog(
  of: LogOf,
  signal: AbortSignal,
  parts: Parts = { page: readPage, stream: openStream, wait },
): AsyncGenerator<LogNews> {
  let after = 0;
  let begun = false;
  let failures = 0;
  while (!signal.aborted) {
    let pause = 0;
    try {
      for (;;) {
        const page = await parts.page(of, after, signal);
        const more = page.next_after > after;
        after = Math.max(after, page.next_after);
        if (page.items.length > 0 || !begun) yield { lines: page.items.map(logEntry) };
        begun = true;
        if (page.ended) {
          yield { ended: true };
          return;
        }
        if (!more) break;
      }
      let open = false;
      let last: string | undefined;
      for await (const some of parts.stream(of, after, signal)) {
        if (!open) yield { connected: true };
        open = true;
        if (some.length > 0) failures = 0;
        const lines: LogEntry[] = [];
        for (const e of some) {
          if (e.event === "line") {
            // The event is the stored line itself; its id says where the next one starts.
            const entry = logEntry({ offset: Number(e.id), line: e.data });
            after = Math.max(after, entry.offset);
            lines.push(entry);
          } else if (e.event === "end") {
            last = (JSON.parse(e.data) as { reason?: string }).reason;
          }
        }
        if (lines.length > 0) yield { lines };
      }
      if (last === "final") {
        yield { ended: true };
        return;
      }
      // `idle` and `max_age` are the server's limits: go on at once. Without an `end` the connection was cut.
      if (last === undefined) failures += 1;
    } catch (e) {
      if (signal.aborted) return;
      if (!begun || settled(e)) throw e;
      failures += 1;
      if (e instanceof ApiError) pause = (e.retryAfterSeconds ?? 0) * 1000;
    }
    if (failures > 0) {
      if (failures > 1 && pause === 0) yield { connected: false };
      await parts.wait(Math.max(pause, Math.min(30_000, 1000 * 2 ** (failures - 1))), signal);
    }
  }
}

/** The most pages read to find why an attempt failed. */
export const FAILURE_PAGES = 20;

/** The last error line of a log, or `null` when it has none or goes on past `FAILURE_PAGES`. The server's error line
 * names no statement: it is about the one that started before it and has not finished. A line that gives a statement
 * with its SQL starts it, one without ends it. */
export async function failureLine(of: LogOf, read: typeof readPage = readPage): Promise<LogEntry | null> {
  let found: LogEntry | null = null;
  let open: Pick<LogEntry, "statement" | "sql" | "queryId"> = {};
  let after = 0;
  for (let n = 0; n < FAILURE_PAGES; n += 1) {
    const page = await read(of, after);
    for (const l of page.items.map(logEntry)) {
      if (l.level === "error") found = l.statement === undefined ? { ...l, ...open } : l;
      else if (l.statement !== undefined)
        open = l.sql === undefined ? {} : { statement: l.statement, sql: l.sql, queryId: l.queryId };
    }
    if (page.ended || page.next_after <= after) return found;
    after = page.next_after;
  }
  return null;
}

/** Why an attempt failed, in words: see `failureLine`. */
export const failureLineQuery = (of: LogOf | undefined) => ({
  queryKey: ["w", of?.ws, "run", "one", of?.run, "failure", of?.task, of?.pass, of?.attempt] as const,
  queryFn: () => (of ? failureLine(of) : null),
  enabled: of !== undefined,
  retry: false,
});
