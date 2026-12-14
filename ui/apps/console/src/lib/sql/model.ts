// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The SQL editor's model (UI1-5a): what a statement's state means on the page, which text a run sends, how a
// result value is shown, and how many rows the console holds. No DOM, no calls.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/sql.ts";

// The Queries pages share these without loading the editor's messages.
import { dataBytes, durationText } from "#lib/format.ts";

export { dataBytes, durationText };
export { isTerminal } from "./statement.ts";

export type Statement = components["schemas"]["Statement"];
type ErrorObject = components["schemas"]["ErrorObject"];
export type StatementState = components["schemas"]["StatementState"];
export type ResultColumn = components["schemas"]["ResultColumn"];
export type ResultPage = components["schemas"]["ResultPage"];
export type Cell = unknown;

/**
 * The most rows the console holds for one result (pages of at most 10,000 rows or 16 MiB each): past it the grid
 * stops reading and says the result is truncated, with "download all" (UI1-5b). 100,000 rows of a dozen short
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

const NUMERIC = /^(tinyint|smallint|int|integer|bigint|long|short|byte|float|double|real|decimal|numeric)\b/i;

/** The files a whole result downloads as (Parquet). */
export const DOWNLOAD_FORMATS = ["csv", "parquet"] as const;
export type DownloadFormat = (typeof DOWNLOAD_FORMATS)[number];

/**
 * The whole result as one file: the rows path with `download` (the parameter is the console's proposal). A plain
 * same-origin link while the rows go through `platformd` (BP4, the cookie's `/api/` path), so the browser writes the
 * file to disk as it arrives and the tab never holds the result; `platformd` audits `result.download` with the row
 * count. `workspace` is the id (`workspaceIdQuery`); no link until it is known.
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

/** Numbers are right-aligned in the grid (wireframe sql-editor.html, `.num`). */
export function isNumeric(type: string): boolean {
  return NUMERIC.test(type.trim());
}

/**
 * A value as the grid shows it. Values arrive as JSON (HQ8): 64-bit integers, decimals, dates and times already
 * as the engine's strings, so nothing is re-rounded or shifted to the browser's zone; nested values as JSON text.
 * `null` is returned for SQL NULL so the grid can mark it apart from the string "null".
 */
export function cellText(value: Cell): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") return String(value);
  return JSON.stringify(value);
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

export type StatementEstimate = components["schemas"]["StatementEstimate"];

/** The read threshold when the workspace sets none (UI8: default 10 GB, decimal as the decision says it). */
export const CONFIRM_ABOVE_BYTES = 10_000_000_000;

/**
 * Whether a run asks first (UI8): the plan's estimate reads more than the workspace's threshold. No estimate (a
 * stopped compute answers `null`, never starting it; or the estimate call failed) never asks: the run goes ahead.
 */
export function needsConfirm(e: StatementEstimate | undefined): boolean {
  const bytes = e?.estimate?.bytes;
  return bytes != null && bytes > (e?.confirm_above_bytes ?? CONFIRM_ABOVE_BYTES);
}

/** What a confirmation covers: the same text on the same compute is asked about once per tab. */
export function askKey(text: string, compute: string): string {
  return `${compute}\u0000${text}`;
}

/** `0.023 credits`: a finished run's metered cost (UI8); null without a price (open edition). */
export function costText(s: Pick<Statement, "credits">): string | null {
  const c = s.credits;
  if (c == null) return null;
  // Two significant digits below one credit, three above; the message formats the number in the person's locale.
  return m.cost({ count: Number(c.toPrecision(c < 1 ? 2 : 3)) });
}

const DECIMAL = ["bytes", "KB", "MB", "GB", "TB", "PB"];

/** `12 GB`: an estimate and the read threshold, in the decimal units UI8 states its 10 GB default in. */
export function decimalBytes(n: number, locale?: string): string {
  let v = n;
  let u = 0;
  while (v >= 1000 && u < DECIMAL.length - 1) {
    v /= 1000;
    u++;
  }
  return `${new Intl.NumberFormat(locale, { maximumFractionDigits: u === 0 ? 0 : 1 }).format(v)} ${DECIMAL[u]}`;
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

export type StatementCompletion = components["schemas"]["StatementCompletion"];
export type CompletionItem = components["schemas"]["CompletionItem"];
export type ParseError = components["schemas"]["ParseError"];

/** CodeMirror's icon names for the kinds of name the completion answers. */
const COMPLETION_TYPE: Record<CompletionItem["kind"], string> = {
  keyword: "keyword",
  function: "function",
  catalog: "namespace",
  schema: "namespace",
  table: "type",
  view: "type",
  column: "property",
};

export function completionType(kind: CompletionItem["kind"]): string {
  return COMPLETION_TYPE[kind];
}

/**
 * The text to underline for a parse error: from the engine's 1-based line and column (in characters, so a character
 * outside the BMP counts once) to the end of the word there, at least one character; at a line's end the last
 * character before it, so the mark stays visible. Null when the position is outside the text.
 */
export function parseErrorRange(text: string, e: Pick<ParseError, "position">): { from: number; to: number } | null {
  const { line, column } = e.position;
  if (!Number.isInteger(line) || line < 1) return null;
  const lines = text.split("\n");
  if (line > lines.length) return null;
  const start = lines.slice(0, line - 1).reduce((n, l) => n + l.length + 1, 0);
  const lineText = lines[line - 1] ?? "";
  // Characters to UTF-16 units: walk the line by code points.
  let unit = 0;
  let chars = 1;
  for (const ch of lineText) {
    if (chars >= (column ?? 1)) break;
    unit += ch.length;
    chars += 1;
  }
  if (column !== undefined && column > chars) unit = lineText.length;
  const word = /^[\p{L}\p{N}_]+/u.exec(lineText.slice(unit))?.[0].length ?? 0;
  if (unit >= lineText.length)
    return lineText.length === 0
      ? { from: start, to: start }
      : { from: start + lineText.length - 1, to: start + lineText.length };
  return { from: start + unit, to: start + unit + Math.max(word, 1) };
}
