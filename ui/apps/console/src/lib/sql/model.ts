// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL editor's model (UI1-5a): what a statement's state means on the page, which text a run sends, how a
// result value is shown, and how many rows the console holds. No DOM, no calls.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { Compute } from "#lib/computes/model.ts";
import { stateView, type StateView } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/sql.ts";

// The Queries pages share these without loading the editor's messages.
import { dataBytes, durationText } from "#lib/format.ts";

import { cellText, isNumeric, type Cell } from "./cells.ts";

export { dataBytes, durationText };
export { cellText, isNumeric, type Cell };
export { isTerminal } from "./statement.ts";

export type Statement = components["schemas"]["Statement"];
type ErrorObject = components["schemas"]["ErrorObject"];
export type StatementState = components["schemas"]["StatementState"];
export type ResultColumn = components["schemas"]["ResultColumn"];
export type ResultPage = components["schemas"]["ResultPage"];

/**
 * The most rows the console holds for one result (pages of at most 10,000 rows or 16 MiB each): past it the grid
 * stops reading and says the result is truncated, with "download all". 100,000 rows of a dozen short
 * columns stay well under the tab's memory; a wide result reaches the page byte limit first.
 */
export const HOLD_ROWS = 100_000;

/** Read the next page when the last shown row is this close to the end of what is loaded. */
export const READ_AHEAD_ROWS = 200;

/** The text a run sends: the selection when there is one (not only spaces), else the whole statement. */
export function runText(doc: string, selection: string): { text: string; selection: boolean } {
  return selection.trim() !== "" ? { text: selection, selection: true } : { text: doc, selection: false };
}

/** Whether a run can start: a compute to run on, some text, and no run of this tab still going. */
export function canRun(text: string, compute: string | null, busy: boolean): boolean {
  return compute !== null && !busy && text.trim() !== "";
}

/** The files a whole result downloads as. */
export const DOWNLOAD_FORMATS = ["csv", "parquet"] as const;
export type DownloadFormat = (typeof DOWNLOAD_FORMATS)[number];

/**
 * The whole result as one file: the rows path with `download`. A plain same-origin link while the rows go
 * through `platformd` (BP4, the cookie's `/api/` path), so the browser writes the file to disk as it arrives and the
 * tab never holds the result; `platformd` audits `result.download`. The server answers it for a succeeded statement
 * only. `workspace` is the id (`workspaceIdQuery`); no link until it is known.
 */
export function downloadHref(
  workspace: string | undefined,
  statement: string,
  format: DownloadFormat,
): string | undefined {
  if (workspace === undefined) return undefined;
  return `/api/v1/w/${encodeURIComponent(workspace)}/statements/${encodeURIComponent(statement)}/result?download=${format}`;
}

/** The download's file name: the query file's name with the format's extension, or "result" for a new query. */
export function downloadName(file: string | undefined, format: DownloadFormat): string {
  const name = file ? file.slice(file.lastIndexOf("/") + 1).replace(/\.sql$/i, "") : "";
  return `${name.trim() === "" ? "result" : name}.${format}`;
}

/** A column's width in px: its name and type, or a typical value, whichever is wider, within 72 to 360. */
export function columnWidth(column: ResultColumn): number {
  const CH = 8; // 13 px mono is about 8 px a character
  const PAD = 28;
  const typical = isNumeric(column.type) ? 10 : /^(date|timestamp)/i.test(column.type) ? 20 : 16;
  const chars = Math.max(column.name.length, column.type.length, typical);
  return Math.min(360, Math.max(72, chars * CH + PAD));
}

/** Elapsed time of a statement: the engine's figure once finished, else from its submit time to now. */
export function elapsedMs(s: Pick<Statement, "elapsed_ms" | "submitted_at" | "finished_at">, now: number): number {
  if (s.elapsed_ms != null) return s.elapsed_ms;
  const start = Date.parse(s.submitted_at);
  const end = s.finished_at ? Date.parse(s.finished_at) : now;
  return Number.isFinite(start) && Number.isFinite(end) ? Math.max(0, end - start) : 0;
}

/** The progress line while a statement is not finished. */
export function progressText(s: Statement | undefined, computeState: string | undefined): string {
  if (!s) return m.submitting();
  if (s.state === "pending") {
    if (computeState === "starting" || s.compute_start_seconds != null)
      return s.compute_start_seconds != null
        ? m.startingCompute({ compute: s.compute, seconds: s.compute_start_seconds })
        : m.startingComputeNoTime({ compute: s.compute });
    return m.queued({ compute: s.compute });
  }
  return s.stage ?? m.running();
}

/**
 * The compute a pending statement waits for, once it failed: its state, what that means for the statement, and why
 * it failed. Null while there is nothing wrong to say. The computes are read apart from the statement, so its own
 * compute is looked up by name: the picker may show another one by now.
 */
export function failedCompute(
  s: Statement | undefined,
  computes: Pick<Compute, "name" | "state" | "last_failure">[],
): { view: StateView; text: string; reason: string | null } | null {
  if (s?.state !== "pending") return null;
  const c = computes.find((x) => x.name === s.compute);
  if (c?.state !== "failed" && c?.state !== "failed_restarting") return null;
  return {
    view: stateView(c.state),
    text:
      c.state === "failed"
        ? m.computeFailed({ compute: s.compute })
        : m.computeFailedRestarting({ compute: s.compute }),
    // The engine's own words when there are any, else the failure's stable word.
    reason: c.last_failure
      ? c.last_failure.message?.trim() || m.computeFailedReason({ reason: c.last_failure.reason })
      : null,
  };
}

/**
 * Whether the next page should be read: more exists, nothing in flight, the last read did not fail (after a
 * failure only the person's "Try again" reads it, never the scroll), under the hold, and the end in sight.
 */
export function shouldReadMore(o: {
  loaded: number;
  lastVisible: number;
  hasNext: boolean;
  fetching: boolean;
  failed: boolean;
}): boolean {
  return o.hasNext && !o.fetching && !o.failed && o.loaded < HOLD_ROWS && o.lastVisible >= o.loaded - READ_AHEAD_ROWS;
}

/** How long to wait before a page that came back empty is asked again (the server itself waits a few seconds for rows). */
export const EMPTY_PAGE_PAUSE_MS = 1_000;

/**
 * Why a result page could not be read:
 * - `gone`: the compute no longer holds that page; the rows shown stay, the rest needs a new run;
 * - `notShown`: the rows cannot be shown here (a type or a row too large); reading again does not help;
 * - `expired`: the result's hour is over;
 * - `ended`: the statement ended while it was read; its own state says how;
 * - `wait`: the rows are not ready yet; ask again;
 * - `failed`: anything else; the person may try again.
 */
export type ResultProblem = "gone" | "notShown" | "expired" | "ended" | "wait" | "failed";

/** `running`: the statement was still running by the console's last read of it. */
export function resultProblem(error: unknown, running: boolean): ResultProblem {
  if (!(error instanceof ApiError)) return "failed";
  if (error.body?.class === "KRISHIV_STATEMENT_PAGE_GONE") return "gone";
  if (error.body?.class === "KRISHIV_STATEMENT_NOT_FINISHED") return "wait";
  if (error.status === 422) return "notShown";
  if (error.status === 410 || error.code === "KRISHIV_STATEMENT_EXPIRED") return running ? "ended" : "expired";
  if (error.status === 409 && running) return "ended";
  return "failed";
}

/** When to read on: `now`, `soon` (after a pause: the last read brought no rows) or not at all. */
export function nextPageRead(o: {
  loaded: number;
  lastVisible: number;
  hasNext: boolean;
  problem: ResultProblem | undefined;
  /** Rows of the last page read; undefined before the first. */
  lastPageRows: number | undefined;
}): "now" | "soon" | "none" {
  if (o.problem === "wait") return "soon";
  if (!shouldReadMore({ ...o, fetching: false, failed: o.problem !== undefined })) return "none";
  return o.lastPageRows === 0 ? "soon" : "now";
}

/** The rows of the loaded pages, cut at the hold; `truncated` when rows remain unread past it. */
export function heldRows(pages: readonly Pick<ResultPage, "rows" | "next_page_token">[]): {
  rows: Cell[][];
  truncated: boolean;
} {
  const rows: Cell[][] = [];
  for (const p of pages) {
    for (const r of p.rows) {
      if (rows.length === HOLD_ROWS) return { rows, truncated: true };
      rows.push(r as Cell[]);
    }
  }
  const last = pages.at(-1);
  return { rows, truncated: rows.length >= HOLD_ROWS && !!last?.next_page_token };
}

/**
 * How many rows a finished statement gave, with its time. The engine may not count them (`row_count` null): then the
 * rows read are the whole result only once no page is left, and before the first rows there is no count to say. A
 * page that is offered can turn out empty, so more rows are possible, not certain.
 */
export function rowsLine(o: {
  rowCount: number | null | undefined;
  held: number;
  ended: boolean;
  time: string;
}): string {
  if (o.rowCount != null) return m.rowsIn({ count: o.rowCount, time: o.time });
  if (o.ended) return m.rowsIn({ count: o.held, time: o.time });
  if (o.held === 0) return m.commandDone({ time: o.time });
  return m.firstRowsIn({ count: o.held, time: o.time });
}

/**
 * The 1-based line and column (in characters, as `editorPosition` takes them) of the engine's error, from its
 * `position`: 0-based offsets into the UTF-8 bytes of the text sent. Null when it names no place, or a place that
 * is not the start of a character inside the text that ran.
 */
export function errorPosition(
  s: Pick<Statement, "error"> | undefined,
  ranText: string,
): { line: number; column: number } | null {
  const start = s?.error?.position?.start;
  if (start == null || !Number.isInteger(start) || start < 0) return null;
  let bytes = 0;
  let line = 1;
  let column = 1;
  for (const ch of ranText) {
    if (bytes === start) return { line, column };
    if (bytes > start) return null;
    bytes += utf8Length(ch);
    if (ch === "\n") {
      line += 1;
      column = 1;
    } else column += 1;
  }
  return null;
}

/**
 * A failed statement's `error` as the error object ErrorState shows: platformd's failure carries the class, SQLSTATE
 * and sentence, and no `code` or support id of its own (the statement is the record, not a failed request).
 */
export function failureBody(f: NonNullable<Statement["error"]>): ErrorObject {
  return { ...f, code: f.code ?? "statement_failed", support_id: f.support_id ?? "" };
}

/** The UTF-8 length of one code point. */
function utf8Length(ch: string): number {
  const c = ch.codePointAt(0) ?? 0;
  return c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
}

/** A 1-based column in characters (code points, as the engine counts) to one in UTF-16 units (as the editor counts). */
export function unitColumn(lineText: string, column: number): number {
  let unit = 1;
  let chars = 1;
  for (const ch of lineText) {
    if (chars >= column) return unit;
    unit += ch.length;
    chars += 1;
  }
  return unit + (column - chars);
}

/**
 * The engine's position is in the text that ran, its column in characters; a selection run starts at `from` (0-based
 * line, UTF-16 column) of the editor, so the editor's line is the engine's plus that line, and on the selection's
 * first line the column moves too. `text` (the text that ran) turns the column into the editor's UTF-16 units.
 */
export function editorPosition(
  at: { line: number; column?: number },
  from: { line: number; column: number },
  text = "",
): { line: number; column?: number } {
  if (at.column === undefined) return { line: at.line + from.line, column: undefined };
  const units = unitColumn(text.split("\n")[at.line - 1] ?? "", at.column);
  return { line: at.line + from.line, column: at.line === 1 ? units + from.column : units };
}

/** `0.023 credits`: a finished run's metered cost (UI8); null without a price (open edition). */
export function costText(s: Pick<Statement, "credits">): string | null {
  const c = s.credits;
  if (c == null) return null;
  // Two significant digits below one credit, three above; the message formats the number in the person's locale.
  return m.cost({ count: Number(c.toPrecision(c < 1 ? 2 : 3)) });
}

export type PlanNode = components["schemas"]["PlanNode"];

/** The result tabs; Profile is a link to the Query page, not a tab of its own. */
export const RESULT_TABS = ["results", "plan", "messages"] as const;
export type ResultTab = (typeof RESULT_TABS)[number];

/** The tab a roving-tabindex key moves to (Arrow keys wrap, Home and End go to the ends); null for any other key. */
export function tabAfterKey(current: ResultTab, key: string): ResultTab | null {
  const i = RESULT_TABS.indexOf(current);
  const n = RESULT_TABS.length;
  if (key === "ArrowRight") return RESULT_TABS[(i + 1) % n] ?? null;
  if (key === "ArrowLeft") return RESULT_TABS[(i + n - 1) % n] ?? null;
  if (key === "Home") return RESULT_TABS[0];
  if (key === "End") return RESULT_TABS[n - 1] ?? null;
  return null;
}

/**
 * The plan as indented lines, the root (the first node) at depth 0 and each input one deeper, in the order the
 * nodes name them. A node reached a second time (a shared input, or a cycle in a damaged record) is shown once, with
 * `repeat` set, and not walked again; ids that name no node are skipped.
 */
export function planLines(nodes: readonly PlanNode[]): { id: number; name: string; depth: number; repeat: boolean }[] {
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const seen = new Set<number>();
  const out: { id: number; name: string; depth: number; repeat: boolean }[] = [];
  const root = nodes[0];
  if (!root) return out;
  const stack: { node: PlanNode; depth: number }[] = [{ node: root, depth: 0 }];
  while (stack.length > 0) {
    const top = stack.pop();
    if (!top) break;
    const { node, depth } = top;
    const repeat = seen.has(node.id);
    out.push({ id: node.id, name: node.name, depth, repeat });
    if (repeat) continue;
    seen.add(node.id);
    for (let i = node.children.length - 1; i >= 0; i--) {
      const child = byId.get(node.children[i] ?? -1);
      if (child) stack.push({ node: child, depth: depth + 1 });
    }
  }
  return out;
}

/** `14:03:07`: a moment of the statement's life, in the person's locale and zone. Empty for an unreadable time. */
export function clockText(iso: string | null | undefined, locale?: string): string {
  const t = iso ? Date.parse(iso) : NaN;
  if (!Number.isFinite(t)) return "";
  return new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(t);
}

/**
 * The Messages tab: what happened to the statement, in order, with the moment of each step it has, then what the
 * page did with the result (cut at the hold, an oversized row). Text only; never the statement's text or values.
 */
export function messageLines(
  s: Pick<
    Statement,
    | "submitted_at"
    | "started_at"
    | "finished_at"
    | "elapsed_ms"
    | "row_count"
    | "bytes_read"
    | "credits"
    | "compute"
    | "compute_start_seconds"
  >,
  o: { truncated: boolean; oversized: boolean; locale?: string },
): { at: string; text: string }[] {
  const lines: { at: string; text: string }[] = [];
  lines.push({ at: clockText(s.submitted_at, o.locale), text: m.msgSubmitted({ compute: s.compute }) });
  if (s.compute_start_seconds != null)
    lines.push({ at: "", text: m.msgComputeStarted({ compute: s.compute, seconds: s.compute_start_seconds }) });
  if (s.started_at) lines.push({ at: clockText(s.started_at, o.locale), text: m.msgStarted() });
  if (s.finished_at || s.elapsed_ms != null)
    lines.push({
      at: clockText(s.finished_at, o.locale),
      text: m.msgFinished({ time: durationText(elapsedMs(s, Date.now()), o.locale) }),
    });
  if (s.row_count != null) lines.push({ at: "", text: m.msgRows({ count: s.row_count }) });
  if (s.bytes_read != null) lines.push({ at: "", text: m.readBytes({ bytes: dataBytes(s.bytes_read, o.locale) }) });
  const cost = costText(s);
  if (cost) lines.push({ at: "", text: cost });
  if (o.truncated)
    lines.push({ at: "", text: m.truncated({ rows: new Intl.NumberFormat(o.locale).format(HOLD_ROWS) }) });
  if (o.oversized) lines.push({ at: "", text: m.oversizedRow() });
  return lines;
}
