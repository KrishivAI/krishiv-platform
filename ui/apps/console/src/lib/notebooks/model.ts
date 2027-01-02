// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook page's model: the `.ipynb` the relay serves read into
// cells, the file the page saves (code only: no outputs, no execution counts), cell ids, the read-only reasons a
// file carries, and Jupyter's command-mode keys. No DOM, no calls.

/** The cell kinds the page edits. A SQL cell is a code cell whose `metadata.krishiv.language` is "sql". */
export type CellKind = "sql" | "python" | "markdown";

export interface NotebookCell {
  id: string;
  kind: CellKind;
  source: string;
  /** The cell's metadata as read; written back unchanged but for the language keys (`languageMetadata`). */
  metadata: Record<string, unknown>;
  /** The cell's other fields as read (a Markdown cell's `attachments` hold its pasted images), written back. */
  fields?: Record<string, unknown>;
  /** A `raw` cell of the file: kept and written back, never edited (it has no kind the page runs). */
  raw?: boolean;
}

/** Why a file opens read-only; the page says which. */
export type ReadOnlyReason = "newer-format" | "too-large" | "not-notebook" | "no-saving";

export interface Notebook {
  cells: NotebookCell[];
  /** The file's top-level metadata (`kernelspec`, `metadata.krishiv`, …), written back unchanged. */
  metadata: Record<string, unknown>;
  /** The cells had no ids, or invalid or repeated ones: the page gave them new ids, and the first save writes 4.5. */
  idsAssigned: boolean;
  /** The file came with outputs (`stored_outputs` on the relay's read, or outputs in the cells themselves). */
  storedOutputs: boolean;
  /** Set when the page may not save this file whatever the person's rights. */
  readOnly?: ReadOnlyReason;
}

/** `metadata.krishiv.format_version` this console reads and writes (N reads N-1). */
export const FORMAT_VERSION = 1;

/** The largest file the page edits (the catalog's small-file path, 16 MiB). */
export const MAX_FILE_BYTES = 16 * 1024 * 1024;

/** nbformat's cell id pattern: an id becomes part of an object path, so nothing else is kept. */
const CELL_ID = /^[A-Za-z0-9_-]{1,64}$/;

/** A new cell id: 8 hex characters from the browser's random source, as JupyterLab makes them. */
export function newCellId(taken: ReadonlySet<string> = new Set()): string {
  for (;;) {
    const bytes = crypto.getRandomValues(new Uint8Array(4));
    const id = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
    if (!taken.has(id)) return id;
  }
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** nbformat keeps `source` as a string or a list of lines that join to it. */
function sourceText(v: unknown): string {
  if (typeof v === "string") return v;
  if (Array.isArray(v)) return v.filter((s): s is string => typeof s === "string").join("");
  return "";
}

const isSql = (v: unknown) => typeof v === "string" && v.toLowerCase() === "sql";

/**
 * The kind of a code cell: SQL by `metadata.krishiv.language`, else the notebook's language (Python is the only
 * kernel). The bare `metadata.language`, the key of the `.py` form, is read too when the first is not there.
 */
function codeKind(metadata: Record<string, unknown>): CellKind {
  const own = isRecord(metadata.krishiv) ? metadata.krishiv.language : undefined;
  return isSql(own ?? metadata.language) ? "sql" : "python";
}

/** A cell's metadata as saved: `krishiv.language` is "sql" on a SQL cell and on no other; a bare "sql" goes. */
function languageMetadata(metadata: Record<string, unknown>, kind: CellKind): Record<string, unknown> {
  const meta = { ...metadata };
  if (isSql(meta.language)) delete meta.language;
  const krishiv = isRecord(meta.krishiv) ? { ...meta.krishiv } : {};
  if (kind === "sql") return { ...meta, krishiv: { ...krishiv, language: "sql" } };
  if (!isSql(krishiv.language)) return meta;
  delete krishiv.language;
  if (Object.keys(krishiv).length > 0) return { ...meta, krishiv };
  delete meta.krishiv;
  return meta;
}

/** The columns of a cell's chart, kept in `metadata.krishiv.chart`; without one its rows are a table. */
export type CellChart = { x: string; y: string };

export function cellChart(metadata: Record<string, unknown>): CellChart | undefined {
  const chart = isRecord(metadata.krishiv) ? metadata.krishiv.chart : undefined;
  if (!isRecord(chart)) return undefined;
  const name = (v: unknown) => (typeof v === "string" ? v : "");
  return { x: name(chart.x), y: name(chart.y) };
}

/** `metadata` with the cell's chart, or without one. */
export function withChart(metadata: Record<string, unknown>, chart: CellChart | undefined): Record<string, unknown> {
  const { krishiv: own, ...rest } = metadata;
  const krishiv = isRecord(own) ? { ...own } : {};
  if (chart) krishiv.chart = chart;
  else delete krishiv.chart;
  return Object.keys(krishiv).length > 0 ? { ...rest, krishiv } : rest;
}

/** The fields of a cell the page reads or sets itself; any other is kept as it came. */
const OWN_FIELDS: readonly string[] = ["id", "cell_type", "metadata", "source", "outputs", "execution_count"];

function otherFields(c: Record<string, unknown>): Pick<NotebookCell, "fields"> {
  const rest = Object.entries(c).filter(([k]) => !OWN_FIELDS.includes(k));
  return rest.length > 0 ? { fields: Object.fromEntries(rest) } : {};
}

/**
 * Reads the relay's `.ipynb` into cells. `bytes` is the file's size (the cap is on the file, not the parsed text).
 * A file that is not a notebook of format 4 opens read-only as "not-notebook" with no cells.
 */
export function parseNotebook(
  text: string,
  opts: { bytes?: number; storedOutputs?: boolean; readOnly?: boolean } = {},
): Notebook {
  let doc: unknown;
  try {
    doc = JSON.parse(text);
  } catch {
    doc = undefined;
  }
  return readNotebook(doc, { bytes: opts.bytes ?? new TextEncoder().encode(text).length, ...opts });
}

/**
 * `parseNotebook` for a document already parsed (the relay's read carries it as JSON); `bytes` is the file's size.
 * `readOnly`: the page will not save this file, so cells without ids get theirs from their places, the same at each
 * open, and the outputs stored under them are found again.
 */
export function readNotebook(
  doc: unknown,
  opts: { bytes: number; storedOutputs?: boolean; readOnly?: boolean },
): Notebook {
  const tooLarge = opts.bytes > MAX_FILE_BYTES;
  if (!isRecord(doc) || doc.nbformat !== 4 || !Array.isArray(doc.cells)) {
    return { cells: [], metadata: {}, idsAssigned: false, storedOutputs: false, readOnly: "not-notebook" };
  }
  const metadata = isRecord(doc.metadata) ? doc.metadata : {};
  const krishiv = isRecord(metadata.krishiv) ? metadata.krishiv : {};
  const newer = typeof krishiv.format_version === "number" && krishiv.format_version > FORMAT_VERSION;

  const readOnly: ReadOnlyReason | undefined = tooLarge ? "too-large" : newer ? "newer-format" : undefined;
  const byPlace = opts.readOnly === true || readOnly !== undefined;

  const raw = doc.cells.filter(isRecord);
  // Ids are kept only when every cell has a valid one and none repeats; else every cell gets a new one ("treated
  // like a 4.4 file"), so a repeated id never keys two cells' outputs.
  const ids = raw.map((c) => c.id);
  const valid =
    ids.every((id): id is string => typeof id === "string" && CELL_ID.test(id)) && new Set(ids).size === ids.length;
  const taken = new Set<string>();
  let storedOutputs = opts.storedOutputs ?? false;
  const cells = raw.map((c, i): NotebookCell => {
    const id = valid ? (ids[i] as string) : byPlace ? `cell-${i + 1}` : newCellId(taken);
    taken.add(id);
    const meta = isRecord(c.metadata) ? { ...c.metadata } : {};
    if (Array.isArray(c.outputs) && c.outputs.length > 0) storedOutputs = true;
    const source = sourceText(c.source);
    const common = { id, source, metadata: meta, ...otherFields(c) };
    if (c.cell_type === "markdown") return { ...common, kind: "markdown" };
    if (c.cell_type === "code") return { ...common, kind: codeKind(meta) };
    return { ...common, kind: "markdown", raw: true };
  });
  const idsAssigned = !valid;
  return { cells, metadata, idsAssigned, storedOutputs, readOnly };
}

/**
 * The file the page saves: nbformat 4.5 with every cell's id, code cells with `outputs: []` and
 * `execution_count: null`, so any reader of the volume sees code only; a SQL cell carries
 * `metadata.krishiv.language`; fields the page does not know stay; `metadata.krishiv.format_version` is set. Lines end as the text does; the source is one string (nbformat allows
 * both, and one string diffs as well in Git once formatted by the relay).
 */
export function serializeNotebook(nb: Pick<Notebook, "cells" | "metadata">): string {
  const krishiv = isRecord(nb.metadata.krishiv) ? nb.metadata.krishiv : {};
  const metadata = { ...nb.metadata, krishiv: { ...krishiv, format_version: FORMAT_VERSION } };
  const cells = nb.cells.map((c) => {
    if (c.raw) return { ...c.fields, cell_type: "raw", id: c.id, metadata: c.metadata, source: c.source };
    const metadata = languageMetadata(c.metadata, c.kind);
    if (c.kind === "markdown") return { ...c.fields, cell_type: "markdown", id: c.id, metadata, source: c.source };
    const fields = { ...c.fields };
    // nbformat allows attachments on no code cell: a Markdown cell made code loses them at the save.
    delete fields.attachments;
    return { ...fields, cell_type: "code", id: c.id, metadata, source: c.source, outputs: [], execution_count: null };
  });
  return `${JSON.stringify({ nbformat: 4, nbformat_minor: 5, metadata, cells }, null, 1)}\n`;
}

/** A new, empty cell of `kind` with an id no cell of `cells` has. */
export function newCell(cells: readonly NotebookCell[], kind: CellKind): NotebookCell {
  return { id: newCellId(new Set(cells.map((c) => c.id))), kind, source: "", metadata: {} };
}

/** `cells` with a new cell of `kind` above or below the cell at `at` (at the end when `at` is out of range). */
export function insertCell(
  cells: readonly NotebookCell[],
  at: number,
  where: "above" | "below",
  kind: CellKind,
): { cells: NotebookCell[]; index: number } {
  const cell = newCell(cells, kind);
  const index = at < 0 || at >= cells.length ? cells.length : where === "above" ? at : at + 1;
  return { cells: [...cells.slice(0, index), cell, ...cells.slice(index)], index };
}

/** `cells` with the cell at `at` changed to `kind` (`M` / `Y`); its text and id stay, a raw cell is left alone. */
export function changeKind(cells: readonly NotebookCell[], at: number, kind: CellKind): NotebookCell[] {
  return cells.map((c, i) => (i === at && !c.raw ? { ...c, kind } : c));
}

/** `cells` without the cell at `at`, and the index to select after it (the next cell, else the one before). */
export function deleteCell(cells: readonly NotebookCell[], at: number): { cells: NotebookCell[]; index: number } {
  const next = cells.filter((_, i) => i !== at);
  return { cells: next, index: Math.min(at, next.length - 1) };
}

/** `cells` with the cell at `at` moved one place up or down; the same array content when it cannot move. */
export function moveCell(
  cells: readonly NotebookCell[],
  at: number,
  by: -1 | 1,
): { cells: NotebookCell[]; index: number } {
  const to = at + by;
  if (at < 0 || at >= cells.length || to < 0 || to >= cells.length) return { cells: [...cells], index: at };
  const next = [...cells];
  [next[at], next[to]] = [next[to] as NotebookCell, next[at] as NotebookCell];
  return { cells: next, index: to };
}

/**
 * What a key does in command mode (Jupyter's conventions): `Enter` edits the cell, `A`/`B`
 * add above/below, `M`/`Y` make it Markdown/code, `D D` deletes, arrows and `J`/`K` move the selection,
 * `Shift Enter` runs and moves, `Ctrl Enter` runs. `pendingD` is whether the last key was a lone `D`.
 * Modifiers other than Shift (with Enter) and Ctrl/Cmd (with Enter) leave the key to the browser.
 */
export type CommandAction =
  | { kind: "edit" }
  | { kind: "insert"; where: "above" | "below" }
  | { kind: "change"; to: "markdown" | "code" }
  | { kind: "delete" }
  | { kind: "arm-delete" }
  | { kind: "select"; by: -1 | 1 }
  | { kind: "run"; advance: boolean };

export function commandKey(
  e: Pick<KeyboardEvent, "key" | "shiftKey" | "ctrlKey" | "metaKey" | "altKey">,
  pendingD: boolean,
): CommandAction | null {
  const mod = e.ctrlKey || e.metaKey;
  if (e.key === "Enter") {
    if (mod && !e.shiftKey && !e.altKey) return { kind: "run", advance: false };
    if (e.shiftKey && !mod && !e.altKey) return { kind: "run", advance: true };
    if (!e.shiftKey && !mod && !e.altKey) return { kind: "edit" };
    return null;
  }
  if (mod || e.altKey) return null;
  if (e.key === "ArrowUp") return { kind: "select", by: -1 };
  if (e.key === "ArrowDown") return { kind: "select", by: 1 };
  if (e.shiftKey) return null;
  switch (e.key.toLowerCase()) {
    case "a":
      return { kind: "insert", where: "above" };
    case "b":
      return { kind: "insert", where: "below" };
    case "m":
      return { kind: "change", to: "markdown" };
    case "y":
      return { kind: "change", to: "code" };
    case "k":
      return { kind: "select", by: -1 };
    case "j":
      return { kind: "select", by: 1 };
    case "d":
      return pendingD ? { kind: "delete" } : { kind: "arm-delete" };
    default:
      return null;
  }
}

/**
 * The code kind `Y` gives a Markdown cell: the kind of the nearest code cell above it, else SQL (the notebook's
 * first language in the console, since SQL runs without a kernel).
 */
export function codeKindNear(cells: readonly NotebookCell[], at: number): "sql" | "python" {
  for (let i = at - 1; i >= 0; i--) {
    const k = cells[i]?.kind;
    if (k === "sql" || k === "python") return k;
  }
  return "sql";
}

/** The header's name: the last part of the file's path, without `.ipynb`. */
export function notebookName(path: string): string {
  const base = path.slice(path.lastIndexOf("/") + 1);
  return base.replace(/\.ipynb$/i, "") || base;
}
