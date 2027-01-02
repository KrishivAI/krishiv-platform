// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  messageLines,
  nextPageRead,
  placeOf,
  resultProblem,
  rowsLine,
  canRun,
  costText,
  cellText,
  numberText,
  columnWidth,
  dataBytes,
  durationText,
  editorPosition,
  elapsedMs,
  errorPosition,
  failedCompute,
  heldRows,
  HOLD_ROWS,
  isNumeric,
  isTerminal,
  progressText,
  runText,
  shouldReadMore,
  type Statement,
} from "./model.ts";
import { downloadHref, downloadName } from "./downloads.ts";
import { planLines } from "./plan.ts";

const base: Statement = { id: "st1", state: "running", compute: "default", submitted_at: "2026-11-29T10:00:00Z" };

const on = (state: "starting" | "running") => [{ name: "default", state }];

describe("statement states", () => {
  it("knows which states are final", () => {
    expect(["succeeded", "failed", "cancelled"].every((s) => isTerminal(s as Statement["state"]))).toBe(true);
    expect(isTerminal("pending")).toBe(false);
    expect(isTerminal("running")).toBe(false);
    expect(isTerminal(undefined)).toBe(false);
  });

  it("names the compute while it starts, with its time when known", () => {
    expect(progressText({ ...base, state: "pending", compute_start_seconds: 20 }, on("starting"))).toBe(
      "Starting default, about 20 s",
    );
    expect(progressText({ ...base, state: "pending" }, on("starting"))).toBe("Starting default");
    expect(progressText({ ...base, state: "pending" }, on("running"))).toBe("Waiting for default");
  });

  it("says what its own compute waits for before it can start, whichever one the picker shows", () => {
    const start_waiting = {
      reason: "backend_unavailable",
      message: "the backend is unavailable: port_range_exhausted",
      since: "2026-11-29T10:00:00Z",
    };
    const pending: Statement = { ...base, state: "pending", compute_start_seconds: 20 };
    expect(progressText(pending, [{ name: "default", state: "starting", start_waiting }])).toBe(
      "Starting default. This server already runs as many computes as it can. Stop another one.",
    );
    expect(progressText(pending, [{ name: "bi", state: "starting", start_waiting }, ...on("starting")])).toBe(
      "Starting default, about 20 s",
    );
  });

  it("says why a statement waits when its own compute failed, also while that one restarts", () => {
    const pending: Statement = { ...base, state: "pending", compute_start_seconds: 20 };
    const failed = { reason: "start_failed", message: "Port 8080 is taken.", at: "2026-11-29T10:00:05Z" };
    const other = { name: "etl-m", state: "failed" as const, last_failure: failed };
    expect(failedCompute(pending, [other, { name: "default", state: "failed", last_failure: failed }])).toEqual({
      view: { word: "Failed", tone: "err", busy: false },
      text: "The compute default failed. The statement still waits for it.",
      reason: "Port 8080 is taken.",
    });
    expect(
      failedCompute(pending, [
        { name: "default", state: "failed_restarting", last_failure: { ...failed, reason: "crashed", message: null } },
      ]),
    ).toMatchObject({
      text: "The compute default failed and is restarting. The statement waits for it.",
      reason: "Reason: crashed",
    });
    expect(failedCompute(pending, [{ name: "default", state: "failed" }])?.reason).toBeNull();
    // Another compute's failure, a compute that starts, and a statement that runs or was not sent say nothing.
    expect(failedCompute(pending, [other, { name: "default", state: "starting" }])).toBeNull();
    expect(failedCompute(pending, [other])).toBeNull();
    expect(failedCompute(base, [{ name: "default", state: "failed", last_failure: failed }])).toBeNull();
    expect(failedCompute(undefined, [other])).toBeNull();
  });

  it("shows the engine's stage while running, and the send before an id exists", () => {
    expect(progressText({ ...base, stage: "Reading samples.fleet.readings" }, on("running"))).toBe(
      "Reading samples.fleet.readings",
    );
    expect(progressText(base, on("running"))).toBe("Running");
    expect(progressText(undefined, [])).toBe("Sending the statement");
  });
});

describe("what a run sends", () => {
  it("sends the selection when there is one, else the whole text", () => {
    expect(runText("SELECT 1;\nSELECT 2", "SELECT 2")).toEqual({ text: "SELECT 2", selection: true });
    expect(runText("SELECT 1", "")).toEqual({ text: "SELECT 1", selection: false });
    expect(runText("SELECT 1", "  \n")).toEqual({ text: "SELECT 1", selection: false });
  });

  it("needs a compute, some text and no run going", () => {
    expect(canRun("SELECT 1", "default", false)).toBe(true);
    expect(canRun("SELECT 1", null, false)).toBe(false);
    expect(canRun("  ", "default", false)).toBe(false);
    expect(canRun("SELECT 1", "default", true)).toBe(false);
  });
});

describe("values in the grid", () => {
  it("keeps the engine's strings as they are and marks SQL NULL apart from the string", () => {
    expect(cellText("9223372036854775807")).toBe("9223372036854775807");
    expect(cellText("12.50")).toBe("12.50");
    expect(cellText(null)).toBeNull();
    expect(cellText("null")).toBe("null");
    expect(cellText(3)).toBe("3");
    expect(cellText(false)).toBe("false");
    expect(cellText({ a: [1, 2] })).toBe('{"a":[1,2]}');
  });

  it("right-aligns numeric types only", () => {
    expect(isNumeric("bigint")).toBe(true);
    expect(isNumeric("decimal(10,2)")).toBe(true);
    expect(isNumeric("DOUBLE")).toBe(true);
    expect(isNumeric("string")).toBe(false);
    expect(isNumeric("interval day to second")).toBe(false);
    expect(isNumeric("array<int>")).toBe(false);
  });

  it("sizes a column by its name or a typical value, within bounds", () => {
    expect(columnWidth({ name: "id", type: "int", nullable: true })).toBe(132);
    expect(columnWidth({ name: "x".repeat(100), type: "string", nullable: true })).toBe(360);
    expect(columnWidth({ name: "a", type: "timestamp", nullable: true })).toBe(188);
  });
});

describe("figures", () => {
  it("writes durations people read", () => {
    expect(durationText(850)).toBe("850 ms");
    expect(durationText(1400)).toBe("1.4 s");
    expect(durationText(125_000)).toBe("2 min 5 s");
    expect(durationText(59_960)).toBe("1 min 0 s");
    expect(durationText(59_940)).toBe("59.9 s");
    expect(durationText(119_600)).toBe("2 min 0 s");
  });

  it("writes bytes in binary units", () => {
    expect(dataBytes(512)).toBe("512 bytes");
    expect(dataBytes(312 * 1024 ** 2)).toBe("312 MiB");
    expect(dataBytes(1.5 * 1024 ** 3)).toBe("1.5 GiB");
  });

  it("takes the engine's elapsed time, else counts from the submit", () => {
    expect(elapsedMs({ ...base, elapsed_ms: 1400 }, 0)).toBe(1400);
    expect(elapsedMs(base, Date.parse("2026-11-29T10:00:02Z"))).toBe(2000);
    expect(elapsedMs({ ...base, finished_at: "2026-11-29T10:00:03Z" }, Date.parse("2026-11-29T11:00:00Z"))).toBe(3000);
  });
});

describe("result pages", () => {
  it("reads the next page only near the end, when more exists, and under the hold", () => {
    const at = { loaded: 10_000, hasNext: true, fetching: false, failed: false };
    expect(shouldReadMore({ ...at, lastVisible: 9_850 })).toBe(true);
    expect(shouldReadMore({ ...at, lastVisible: 5_000 })).toBe(false);
    expect(shouldReadMore({ ...at, lastVisible: 9_850, hasNext: false })).toBe(false);
    expect(shouldReadMore({ ...at, lastVisible: 9_850, fetching: true })).toBe(false);
    expect(shouldReadMore({ ...at, lastVisible: 9_850, failed: true })).toBe(false);
    expect(shouldReadMore({ ...at, loaded: HOLD_ROWS, lastVisible: HOLD_ROWS - 1 })).toBe(false);
  });

  it("counts the rows only when all are read or the engine counted them", () => {
    const at = { rowCount: null, held: 10_000, ended: false, time: "2.2 s" };
    expect(rowsLine(at)).toBe("First 10,000 rows in 2.2 s. There may be more.");
    expect(rowsLine({ ...at, held: 1 })).toBe("First 1 row in 2.2 s. There may be more.");
    expect(rowsLine({ ...at, held: 0 })).toBe("Done in 2.2 s");
    expect(rowsLine({ ...at, held: 0, ended: true })).toBe("0 rows in 2.2 s");
    expect(rowsLine({ ...at, held: 12_000, ended: true })).toBe("12,000 rows in 2.2 s");
    expect(rowsLine({ ...at, rowCount: 15_000 })).toBe("15,000 rows in 2.2 s");
  });

  it("holds at most HOLD_ROWS rows and says when more were left unread", () => {
    const page = (n: number, next?: string) => ({
      rows: Array.from({ length: n }, (_, i) => [i]),
      next_page_token: next,
    });
    expect(heldRows([page(3)])).toEqual({ rows: [[0], [1], [2]], truncated: false });
    const full = heldRows(Array.from({ length: 10 }, () => page(10_000, "t")));
    expect(full.rows.length).toBe(HOLD_ROWS);
    expect(full.truncated).toBe(true);
    const exact = heldRows([...Array.from({ length: 9 }, () => page(10_000, "t")), page(10_000)]);
    expect(exact.truncated).toBe(false);
    const over = heldRows(Array.from({ length: 11 }, () => page(10_000, "t")));
    expect(over.rows.length).toBe(HOLD_ROWS);
    expect(over.truncated).toBe(true);
  });
});

describe("the failed line", () => {
  const failed = (start: number, stop = start) => ({
    error: { class: "UNRESOLVED_COLUMN", message: "m", position: { start, stop } },
  });
  it("turns the engine's 0-based UTF-8 byte offsets into a 1-based line and column in characters", () => {
    const text = "SELECT\n  device_rgn\nFROM t";
    expect(errorPosition(failed(9, 18), text)).toEqual({ line: 2, column: 3 });
    expect(errorPosition(failed(0), text)).toEqual({ line: 1, column: 1 });
    // The last byte of the text, and the newline itself, are still on their line.
    expect(errorPosition(failed(text.length - 1), text)).toEqual({ line: 3, column: 6 });
    expect(errorPosition(failed(6), text)).toEqual({ line: 1, column: 7 });
  });
  it("counts a character of several bytes once", () => {
    // "é" is 2 bytes, "𝔸" 4 (one character, two UTF-16 units): `x` starts at byte 17.
    const text = "SELECT 'é𝔸', x";
    expect(errorPosition(failed(17), text)).toEqual({ line: 1, column: 14 });
  });
  it("takes the engine's position only inside the text that ran", () => {
    expect(errorPosition(failed(3), "abc")).toBeNull();
    expect(errorPosition(failed(-1), "abc")).toBeNull();
    expect(errorPosition(failed(1.5), "abc")).toBeNull();
    // An offset inside a character (not where one starts) is not a place in this text.
    expect(errorPosition(failed(1), "é")).toBeNull();
    expect(errorPosition({ error: { class: "X", message: "m" } }, "abc")).toBeNull();
    expect(errorPosition({}, "abc")).toBeNull();
    expect(errorPosition(undefined, "abc")).toBeNull();
  });

  it("moves a selection run's position by where the selection starts", () => {
    expect(editorPosition({ line: 1, column: 5 }, { line: 0, column: 0 })).toEqual({ line: 1, column: 5 });
    expect(editorPosition({ line: 2, column: 3 }, { line: 9, column: 4 })).toEqual({ line: 11, column: 3 });
    expect(editorPosition({ line: 1, column: 3 }, { line: 9, column: 4 })).toEqual({ line: 10, column: 7 });
    expect(editorPosition({ line: 1 }, { line: 9, column: 4 })).toEqual({ line: 10, column: undefined });
    // The engine counts characters, the editor UTF-16 units: a character outside the BMP is two units.
    expect(editorPosition({ line: 1, column: 4 }, { line: 0, column: 0 }, "'😀' x")).toEqual({ line: 1, column: 5 });
    expect(editorPosition({ line: 2, column: 3 }, { line: 0, column: 2 }, "1\n😀😀x")).toEqual({ line: 2, column: 5 });
    expect(editorPosition({ line: 1, column: 2 }, { line: 3, column: 6 }, "😀x")).toEqual({ line: 4, column: 9 });
  });
});

describe("the cost of a finished run (UI8)", () => {
  it("shows the metered credits, rounded to what matters", () => {
    expect(costText({ credits: 0.0234 })).toBe("0.023 credits");
    expect(costText({ credits: 1 })).toBe("1 credit");
    expect(costText({ credits: 12.5 })).toBe("12.5 credits");
  });
  it("shows nothing without a price (open edition)", () => {
    expect(costText({})).toBeNull();
  });
});

describe("the plan tab", () => {
  it("indents each input under its node, in the order the node names them", () => {
    const lines = planLines([
      { id: 1, name: "Sort", children: [2] },
      { id: 2, name: "HashJoin", children: [3, 4] },
      { id: 3, name: "Scan a", children: [] },
      { id: 4, name: "Scan b", children: [] },
    ]);
    expect(lines.map((l) => [l.name, l.depth])).toEqual([
      ["Sort", 0],
      ["HashJoin", 1],
      ["Scan a", 2],
      ["Scan b", 2],
    ]);
  });

  it("shows a shared input or a cycle once more, marked, and skips ids that name no node", () => {
    const lines = planLines([
      { id: 1, name: "Union", children: [2, 2, 9] },
      { id: 2, name: "Scan", children: [1] },
    ]);
    expect(lines.map((l) => [l.name, l.depth, l.repeat])).toEqual([
      ["Union", 0, false],
      ["Scan", 1, false],
      ["Union", 2, true],
      ["Scan", 1, true],
    ]);
  });

  it("is empty without nodes", () => {
    expect(planLines([])).toEqual([]);
  });
});

describe("the messages tab", () => {
  const done = {
    compute: "default",
    submitted_at: "2026-11-30T10:00:00Z",
    started_at: "2026-11-30T10:00:20Z",
    finished_at: "2026-11-30T10:00:21.5Z",
    elapsed_ms: 1500,
    row_count: 1,
    bytes_read: 2048,
    credits: 0.0231,
    compute_start_seconds: 19,
  };

  it("lists the steps with their moments, then the figures", () => {
    const lines = messageLines(done, { truncated: false, oversized: false, locale: "en" });
    expect(lines.map((l) => l.text)).toEqual([
      "Sent to default.",
      "default started in 19 s.",
      "Started running.",
      "Finished in 1.5 s.",
      "1 row.",
      "Read 2 KiB.",
      "0.023 credits",
    ]);
    expect(lines[0]?.at).not.toBe("");
    expect(lines[1]?.at).toBe("");
  });

  it("says when the page cut the result or showed a row alone, and leaves out what the statement lacks", () => {
    const lines = messageLines(
      {
        ...done,
        started_at: undefined,
        compute_start_seconds: undefined,
        row_count: undefined,
        bytes_read: undefined,
        credits: undefined,
        submitted_at: "not a time",
      },
      { truncated: true, oversized: true, locale: "en" },
    );
    expect(lines.map((l) => l.text)).toEqual([
      "Sent to default.",
      "Finished in 1.5 s.",
      "Showing the first 100,000 rows, the most the console holds; the rest of the result was not read.",
      "One row of this result is larger than 16 MiB and is shown alone.",
    ]);
    expect(lines[0]?.at).toBe("");
  });
});

describe("reading a result while it runs", () => {
  const error = (status: number, cls?: string, code = "conflict") =>
    new ApiError(status, { code, message: "x", support_id: "sup-1", ...(cls && { class: cls }) });

  it("tells the page errors apart by class, then by status and whether the statement still ran", () => {
    expect(resultProblem(error(409, "KRISHIV_STATEMENT_PAGE_GONE"), true)).toBe("gone");
    expect(resultProblem(error(409, "KRISHIV_STATEMENT_PAGE_GONE"), false)).toBe("gone");
    expect(resultProblem(error(409, "KRISHIV_STATEMENT_NOT_FINISHED"), true)).toBe("wait");
    expect(resultProblem(error(422, "KRISHIV_STATEMENT_TYPE_NOT_SHOWN"), true)).toBe("notShown");
    expect(resultProblem(error(409, "DIVIDE_BY_ZERO"), true)).toBe("ended");
    expect(resultProblem(error(409, "DIVIDE_BY_ZERO"), false)).toBe("failed");
    expect(resultProblem(error(410), true)).toBe("ended");
    expect(resultProblem(error(410), false)).toBe("expired");
    expect(resultProblem(error(503, undefined, "unavailable"), true)).toBe("failed");
    expect(resultProblem(new TypeError("network"), true)).toBe("failed");
  });

  it("reads on at once after rows, after a pause when a page came empty, and never past a problem", () => {
    const at = { loaded: 10, lastVisible: 9, hasNext: true, problem: undefined, lastPageRows: 10 };
    expect(nextPageRead(at)).toBe("now");
    expect(nextPageRead({ ...at, lastPageRows: 0 })).toBe("soon");
    expect(nextPageRead({ ...at, loaded: 0, lastVisible: -1, lastPageRows: 0 })).toBe("soon");
    expect(nextPageRead({ ...at, hasNext: false })).toBe("none");
    expect(nextPageRead({ ...at, loaded: 10_000 })).toBe("none");
    expect(nextPageRead({ ...at, problem: "failed" })).toBe("none");
    expect(nextPageRead({ ...at, problem: "gone" })).toBe("none");
    expect(nextPageRead({ ...at, hasNext: false, problem: "wait", lastPageRows: undefined })).toBe("soon");
  });
});

describe("download", () => {
  it("asks the rows path for the whole result in the format, names encoded", () => {
    expect(downloadHref("acme", "st-1", "csv")).toBe("/api/v1/w/acme/statements/st-1/result?download=csv");
    expect(downloadHref("a b", "st/2", "parquet")).toBe("/api/v1/w/a%20b/statements/st%2F2/result?download=parquet");
  });

  it("names the file after the query file, or result for a new query", () => {
    expect(downloadName("q/late devices.sql", "csv")).toBe("late devices.csv");
    expect(downloadName("Untitled 2.SQL", "parquet")).toBe("Untitled 2.parquet");
    expect(downloadName("notes.txt", "csv")).toBe("notes.txt.csv");
    expect(downloadName(undefined, "csv")).toBe("result.csv");
    expect(downloadName("q/.sql", "csv")).toBe("result.csv");
  });
});

it("placeOf takes whole numbers from 1 and nothing else", () => {
  const at = (q: string) => placeOf(new URLSearchParams(q));
  expect(at("line=14")).toEqual({ line: 14, column: undefined });
  expect(at("line=14&column=3")).toEqual({ line: 14, column: 3 });
  expect(at("line=14&column=x")).toEqual({ line: 14, column: undefined });
  for (const q of ["", "column=3", "line=0", "line=-1", "line=1.5", "line=1e3", "line=12345678901"])
    expect(at(q)).toBeUndefined();
});

it("sets a number's thousands apart without changing a digit, and leaves names of digits whole", () => {
  expect(numberText("9223372036854775807", "volume")).toBe("9,223,372,036,854,775,807");
  expect(numberText("-1234567.8901", "price")).toBe("-1,234,567.8901");
  expect(numberText("999", "volume")).toBe("999");
  expect(numberText("1e21", "volume")).toBe("1e21");
  expect(numberText("2026", "trade_year")).toBe("2026");
  expect(numberText("1204331", "customer_id")).toBe("1204331");
});
