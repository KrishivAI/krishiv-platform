// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { EventParser, type StreamEvent } from "#lib/api/stream.ts";
import {
  FAILURE_PAGES,
  failureLine,
  followLog,
  KEPT,
  logEntry,
  withLines,
  type LogEntry,
  type LogNews,
  type LogPage,
} from "./log.ts";

const stored = (offset: number, message = `line ${offset}`) => ({
  offset,
  line: JSON.stringify({ time: "2026-11-27T02:00:05Z", source: "platform", level: "info", message }),
});

describe("logEntry", () => {
  it("reads every field of a line", () => {
    const line = JSON.stringify({
      time: "2026-11-27T02:00:05Z",
      level: "error",
      message: "Statement 2 failed",
      statement: 2,
      sql: "SELECT 1/0",
      query_id: "q_1",
      error_class: "DIVIDE_BY_ZERO",
    });
    expect(logEntry({ offset: 9, line })).toEqual({
      offset: 9,
      level: "error",
      text: "Statement 2 failed",
      time: "2026-11-27T02:00:05Z",
      statement: 2,
      sql: "SELECT 1/0",
      queryId: "q_1",
      errorClass: "DIVIDE_BY_ZERO",
    });
  });

  it("shows a line that is no such object as it is", () => {
    for (const line of ["plain text", "null", "3", "[]", '{"message":1}']) {
      expect(logEntry({ offset: 1, line })).toEqual({ offset: 1, level: "info", text: line });
    }
  });
});

describe("withLines", () => {
  const at = (offset: number): LogEntry => ({ offset, level: "info", text: "" });
  it("leaves out what was already read and keeps the newest", () => {
    expect(withLines([at(1), at(2)], [at(2), at(3)]).map((l) => l.offset)).toEqual([1, 2, 3]);
    const many = Array.from({ length: KEPT + 5 }, (_, i) => at(i));
    const kept = withLines([], many);
    expect(kept).toHaveLength(KEPT);
    expect(kept[0]!.offset).toBe(5);
  });
});

describe("followLog", () => {
  const OF = { ws: "acme", run: "run_1", task: "a", pass: 0, attempt: 1 };
  type Step<T> = T | Error;
  const page = (items: number[], next_after: number, ended = false): LogPage => ({
    items: items.map((o) => stored(o)),
    next_after,
    ended,
    repair_pass: 0,
    attempt: 1,
  });
  const line = (offset: number): StreamEvent => ({
    event: "line",
    id: String(offset),
    data: stored(offset).line,
  });
  const end = (reason: string): StreamEvent => ({ event: "end", data: JSON.stringify({ reason, next: null }) });

  /** Runs the reader against answers given in order; what it asked and told, in short. */
  async function run(pages: Step<LogPage>[], streams: Step<StreamEvent[]>[]) {
    const did: string[] = [];
    const told: string[] = [];
    const control = new AbortController();
    const parts = {
      page: (_: unknown, after: number) => {
        did.push(`page ${after}`);
        const next = pages.shift();
        if (next === undefined) {
          control.abort();
          return Promise.reject(new Error("aborted"));
        }
        return next instanceof Error ? Promise.reject(next) : Promise.resolve(next);
      },
      stream: async function* (_: unknown, after: number) {
        did.push(`stream ${after}`);
        const next = streams.shift() ?? [];
        if (next instanceof Error) throw next;
        yield [];
        for (const e of next) yield [e];
      },
      wait: (ms: number) => {
        did.push(`wait ${ms}`);
        return Promise.resolve();
      },
    };
    const say = (n: LogNews) =>
      "lines" in n
        ? `lines ${n.lines.map((l) => l.offset).join(",")}`
        : "ended" in n
          ? "ended"
          : `connected ${n.connected}`;
    for await (const news of followLog(OF, control.signal, parts)) told.push(say(news));
    return { did, told };
  }

  it("reads an ended log by its pages and opens no stream", async () => {
    const { did, told } = await run([page([5, 10], 10), page([15], 15, true)], []);
    expect(did).toEqual(["page 0", "page 10"]);
    expect(told).toEqual(["lines 5,10", "lines 15", "ended"]);
  });

  it("says that an empty log is empty", async () => {
    expect((await run([page([], 0, true)], [])).told).toEqual(["lines ", "ended"]);
  });

  it("follows from the last page's end until the attempt has ended", async () => {
    const { did, told } = await run([page([5], 5), page([], 5)], [[line(9), line(12), end("final")]]);
    expect(did).toEqual(["page 0", "page 5", "stream 5"]);
    expect(told).toEqual(["lines 5", "connected true", "lines 9", "lines 12", "ended"]);
  });

  it("reads the server's own text; a line that is not JSON is shown as it is", async () => {
    const text = `event: line\nid: 40\ndata: ${stored(40, "Statement 1 started").line}\n\nevent: line\nid: 52\ndata: plain text\n\nevent: end\ndata: {"next":null,"reason":"final"}\n\n`;
    const seen: LogEntry[] = [];
    const parts = {
      page: () => Promise.resolve(page([], 0)),
      stream: async function* () {
        yield [];
        yield new EventParser().push(text);
      },
      wait: () => Promise.resolve(),
    };
    for await (const news of followLog(OF, new AbortController().signal, parts)) {
      if ("lines" in news) seen.push(...news.lines);
    }
    expect(seen.map((l) => [l.offset, l.text])).toEqual([
      [40, "Statement 1 started"],
      [52, "plain text"],
    ]);
  });

  it("goes on at once after the server's own limits", async () => {
    const { did } = await run([page([], 0), page([], 9)], [[line(9), end("max_age")], [end("final")]]);
    expect(did).toEqual(["page 0", "stream 0", "page 9", "stream 9"]);
  });

  it("resumes after a cut connection, waiting longer each time, and says so from the second", async () => {
    const { did, told } = await run(
      [page([], 0), page([], 9), new TypeError("network"), page([], 9)],
      [[line(9)], [], [end("final")]],
    );
    expect(did).toEqual([
      "page 0",
      "stream 0",
      "wait 1000",
      "page 9",
      "stream 9",
      "wait 2000",
      "page 9",
      "wait 4000",
      "page 9",
      "stream 9",
    ]);
    expect(told.filter((t) => t.startsWith("connected"))).toEqual([
      "connected true",
      "connected true",
      "connected false",
      "connected false",
      "connected true",
    ]);
    expect(told.at(-1)).toBe("ended");
  });

  it("reads pages meanwhile when no stream is left, after the wait the server asks for", async () => {
    const full = new ApiError(429, undefined, 10);
    const { did, told } = await run([page([], 0), page([7], 7), page([], 7, true)], [full, full]);
    expect(did).toEqual(["page 0", "stream 0", "wait 10000", "page 0", "page 7"]);
    expect(told).toContain("lines 7");
    expect(told).not.toContain("connected false");
  });

  it("throws when the first page fails, and on an answer that stays the same", async () => {
    await expect(run([new TypeError("network")], [])).rejects.toThrow("network");
    await expect(run([page([], 0)], [new ApiError(404, undefined)])).rejects.toMatchObject({ status: 404 });
  });
});

describe("failureLine", () => {
  const OF = { ws: "acme", run: "run_1", task: "a", pass: 0, attempt: 1 };
  const error = (offset: number) => ({ offset, line: JSON.stringify({ level: "error", message: `error ${offset}` }) });

  const page = (items: LogPage["items"], next_after: number, ended = false): LogPage => ({
    items,
    next_after,
    ended,
    repair_pass: 0,
    attempt: 1,
  });

  it("is the last error line, over all pages", async () => {
    const pages: LogPage[] = [
      page([error(1), stored(2)], 2),
      page([error(3), stored(4)], 4),
      page([stored(5)], 5, true),
    ];
    const asked: number[] = [];
    const line = await failureLine(OF, async (_, after) => {
      asked.push(after);
      return pages[asked.length - 1]!;
    });
    expect(line?.text).toBe("error 3");
    expect(asked).toEqual([0, 2, 4]);
  });

  it("is about the statement that started before it and has not finished, over all pages", async () => {
    const said = (offset: number, more: object) => ({
      offset,
      line: JSON.stringify({ level: "info", message: "said", ...more }),
    });
    const first = said(1, { statement: 1, sql: "SELECT 1", query_id: "q_1" });
    const over = said(2, { statement: 1, query_id: "q_1" });
    const second = said(3, { statement: 2, sql: "SELECT 1/0", query_id: "q_2" });
    const last = async (...pages: LogPage[]) => failureLine(OF, () => Promise.resolve(pages.shift()!));
    expect(await last(page([first, over, second], 3), page([stored(4), error(5)], 5, true))).toMatchObject({
      text: "error 5",
      statement: 2,
      sql: "SELECT 1/0",
      queryId: "q_2",
    });
    // After the last statement, or before the first, it is about none.
    expect((await last(page([first, over, error(5)], 5, true)))?.statement).toBeUndefined();
    expect((await last(page([error(1), first], 5, true)))?.statement).toBeUndefined();
  });

  it("gives up on a log that is too long, rather than name an earlier error", async () => {
    let reads = 0;
    const line = await failureLine(OF, async (_, after) => {
      reads += 1;
      return page([error(after + 1)], after + 1);
    });
    expect(line).toBeNull();
    expect(reads).toBe(FAILURE_PAGES);
  });
});
