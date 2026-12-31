// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The changes the editor makes to a dashboard's document. It works on the document as the server stores it, never on
// the reading of it in `document.ts`, so that a field this console does not know is written back as it came.
// Every function returns a new document; nothing is changed in place.
import { isNumeric } from "#lib/sql/cells.ts";
import { GRID_COLUMNS, readGrid, readViz, type Grid, type Source, type Viz } from "./document.ts";
import { columnIndex, type Column } from "./rows.ts";

export type Raw = Readonly<Record<string, unknown>>;

export const DOCUMENT_VERSION = 1;
export const MAX_PANELS = 48;
export const MAX_VARIABLES = 16;
export const MAX_ROWS = 1_000;

const isRaw = (v: unknown): v is Raw => typeof v === "object" && v !== null && !Array.isArray(v);
const raws = (v: unknown): Raw[] => (Array.isArray(v) ? v.filter(isRaw) : []);

export const panelsOf = (doc: Raw): Raw[] => raws(doc.panels);
export const variablesOf = (doc: Raw): Raw[] => raws(doc.variables);

export const blankDocument = (title: string): Raw => ({
  version: DOCUMENT_VERSION,
  title,
  time_range: null,
  refresh: "off",
  variables: [],
  panels: [],
});

/** Whether two parts of a document say the same: a field left out is the same as one that is null. */
export function same(a: unknown, b: unknown): boolean {
  if (a === b || ((a ?? null) === null && (b ?? null) === null)) return true;
  if (Array.isArray(a) && Array.isArray(b)) return a.length === b.length && a.every((v, i) => same(v, b[i]));
  if (!isRaw(a) || !isRaw(b)) return false;
  return [...new Set([...Object.keys(a), ...Object.keys(b)])].every((k) => same(a[k], b[k]));
}

/** `prefix_1`, `prefix_2`, … : the first that is not taken. */
export function freeName(prefix: string, taken: readonly unknown[]): string {
  let n = 1;
  while (taken.includes(`${prefix}_${n}`)) n += 1;
  return `${prefix}_${n}`;
}

/** A name the server takes, made from a title: `Sales, 2026` is `sales_2026`. Empty when the title has no letter. */
export const nameOf = (title: string): string =>
  title
    .normalize("NFKD")
    .toLowerCase()
    .replace(/\p{M}/gu, "")
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^[^a-z]+/, "")
    .slice(0, 64)
    .replace(/_+$/, "");

export const overlap = (a: Grid, b: Grid): boolean =>
  a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

/** The cells as they can be: at least one, inside the 12 columns. */
export function clamp(g: Grid): Grid {
  const w = Math.min(GRID_COLUMNS, Math.max(1, Math.round(g.w)));
  return {
    x: Math.min(GRID_COLUMNS - w, Math.max(0, Math.round(g.x))),
    y: Math.max(0, Math.round(g.y)),
    w,
    h: Math.max(1, Math.round(g.h)),
  };
}

/**
 * The panels with no two over each other: `first` stays where it is and the others, in reading order, go down until
 * they are free. Nothing moves up, so that a gap somebody left stays. Null when a panel would pass the last row.
 */
function settle(panels: readonly Raw[], first: string | null): Raw[] | null {
  const all = panels.map((panel) => ({ panel, grid: readGrid(panel.grid) }));
  const rank = (p: { panel: Raw }) => (first !== null && p.panel.id === first ? 0 : 1);
  const order = [...all].sort((a, b) => rank(a) - rank(b) || a.grid.y - b.grid.y || a.grid.x - b.grid.x);
  const held: Grid[] = [];
  const at = new Map<Raw, Grid>();
  for (const { panel, grid } of order) {
    let g = grid;
    for (let hit = held.find((h) => overlap(h, g)); hit; hit = held.find((h) => overlap(h, g)))
      g = { ...g, y: hit.y + hit.h };
    if (g.y + g.h > MAX_ROWS) return null;
    held.push(g);
    at.set(panel, g);
  }
  // Into the grid as stored, so that a field this console does not know stays.
  return panels.map((p) => {
    const grid = { ...(isRaw(p.grid) ? p.grid : {}), ...at.get(p) };
    return same(p.grid, grid) ? p : { ...p, grid };
  });
}

/** Panels that cannot all fit stay where they are, over each other: `check.ts` names them, and the save waits. */
export const settled = (doc: Raw): Raw => ({ ...doc, panels: settle(panelsOf(doc), null) ?? panelsOf(doc) });

/** The document with a panel put at `grid` and the panels under it pushed down; the same document when it cannot be. */
export function place(doc: Raw, id: string, grid: Grid): Raw {
  const to = clamp(grid);
  const panels = settle(
    panelsOf(doc).map((p) => (p.id === id ? { ...p, grid: to } : p)),
    id,
  );
  return panels ? { ...doc, panels } : doc;
}

export type PanelPatch = { title?: string; source?: Source; viz?: Viz };

export const patchPanel = (doc: Raw, id: string, patch: PanelPatch): Raw => ({
  ...doc,
  panels: panelsOf(doc).map((p) => (p.id === id ? { ...p, ...patch } : p)),
});

export const removePanel = (doc: Raw, id: string): Raw => ({
  ...doc,
  panels: panelsOf(doc).filter((p) => p.id !== id),
});

export const SIZES: Readonly<Record<Viz["type"], { w: number; h: number }>> = {
  number: { w: 3, h: 2 },
  line: { w: 6, h: 5 },
  bar: { w: 6, h: 5 },
  table: { w: 6, h: 5 },
  text: { w: 6, h: 2 },
  unknown: { w: 6, h: 5 },
};

/** A filter's fields as the document has them; its kind is `{type: "text"}`, a list's values or a query's name. */
export const patchVariable = (doc: Raw, i: number, patch: Raw): Raw => ({
  ...doc,
  variables: variablesOf(doc).map((v, at) => (at === i ? { ...v, ...patch } : v)),
});

export const addVariable = (doc: Raw): Raw => {
  const variables = variablesOf(doc);
  const name = freeName(
    "filter",
    variables.map((v) => v.name),
  );
  return { ...doc, variables: [...variables, { name, label: "", kind: { type: "text" }, default: null }] };
};

export const removeVariable = (doc: Raw, i: number): Raw => ({
  ...doc,
  variables: variablesOf(doc).filter((_, at) => at !== i),
});

/** The first free place for a panel of this size, from the top; the row after the last is always free. */
export function freeSpot(panels: readonly Raw[], size: { w: number; h: number }): Grid {
  const held = panels.map((p) => readGrid(p.grid));
  const end = Math.max(0, ...held.map((g) => g.y + g.h));
  for (let y = 0; y < end; y += 1)
    for (let x = 0; x + size.w <= GRID_COLUMNS; x += 1) {
      const g = { x, y, ...size };
      if (!held.some((h) => overlap(h, g))) return g;
    }
  return { x: 0, y: end, ...size };
}

/** The document with one more panel, and the panel's id. */
export function addPanel(doc: Raw, panel: { title: string; source: Source; viz: Viz }): { doc: Raw; id: string } {
  const panels = panelsOf(doc);
  const id = freeName(
    "panel",
    panels.map((p) => p.id),
  );
  const grid = freeSpot(panels, SIZES[panel.viz.type]);
  return { doc: { ...doc, panels: [...panels, { id, ...panel, grid }] }, id };
}

export type Form = "number" | "line" | "bar" | "table";

/**
 * The columns a panel can show. It names a column, and a name finds its first: of two with one name (a join gives
 * them) the second cannot be shown.
 */
export const showable = (columns: readonly Column[]): Column[] =>
  columns.filter((c, i) => columnIndex(columns, c.name) === i);

/**
 * A panel's fields for another form. What both forms have is carried over (a number's value is a chart's first
 * series); what is missing is guessed from the result's columns: the first that is not a number across, the first
 * number up that is not an id.
 */
export function vizAs(form: Form, from: Viz, all: readonly Column[]): Viz {
  if (form === "table") return { type: "table" };
  const columns = showable(all);
  const numbers = columns.filter((c) => isNumeric(c.type));
  const number = (numbers.find((c) => !/(^|_)id$/i.test(c.name)) ?? numbers[0])?.name ?? "";
  const up = from.type === "number" ? [from.value] : from.type === "line" || from.type === "bar" ? from.y : [];
  const y = up.filter((name) => name !== "");
  const shown = y[0] ?? number;
  if (form === "number") return { type: "number", value: shown };
  const other = columns.find((c) => !isNumeric(c.type))?.name ?? columns.find((c) => c.name !== shown)?.name ?? "";
  const x = from.type === "line" || from.type === "bar" ? from.x : "";
  return { type: form, x: x || other, y: y.length > 0 ? y : number ? [number] : [] };
}

/** The panel's fields, with those left empty guessed once its columns are known. */
export function filledIn(panel: Raw, columns: readonly Column[]): Viz | null {
  const viz = readViz(panel.viz);
  if (viz.type === "table" || viz.type === "text" || viz.type === "unknown") return null;
  const next = vizAs(viz.type, viz, columns);
  return same(next, viz) ? null : next;
}
