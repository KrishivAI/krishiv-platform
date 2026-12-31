// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A dashboard as a person arranges it: panels in an order, each with a width, that fill rows from the left. The
// server keeps cells (x, y, w, h). A panel that is moved or made wider lays all of them out again, so that the order
// read from the cells is the order shown; one added or removed leaves the others where somebody put them. Like
// `edit.ts` it works on the stored document and returns a new one, and fields this console does not know stay.
import { GRID_COLUMNS, readGrid, type Panel, type Source, type Viz } from "./document.ts";
import { freeName, MAX_PANELS, MAX_ROWS, overlap, panelsOf, same, SIZES, type Raw } from "./edit.ts";

/** The narrowest a person can make a panel: a quarter of the page. */
export const LEAST_WIDTH = 3;
/** The columns of a very wide window, where a row and a half fit beside each other. */
export const WIDE_COLUMNS = 18;

/** The stored panels in the order they are shown: from the top, and from the left in a row. */
export const inOrder = (doc: Raw): Raw[] =>
  panelsOf(doc)
    .map((panel) => ({ panel, grid: readGrid(panel.grid) }))
    .sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x)
    .map(({ panel }) => panel);

/** The lines of the page's grid that a panel starts and ends at. */
export type Lines = { from: number; to: number };

/**
 * The rows the panels take on the page, where a row is as high as what it shows: one for each height at which a panel
 * starts. So a panel stays under, beside or across from another as it was placed, and no row is empty.
 */
export function linesOf(panels: readonly Panel[]): Map<string, Lines> {
  const tops = [...new Set(panels.map((p) => p.grid.y))].sort((a, b) => a - b);
  return new Map(
    panels.map(({ id, grid: { y, h } }) => {
      const next = tops.findIndex((top) => top >= y + h);
      return [id, { from: tops.indexOf(y) + 1, to: (next < 0 ? tops.length : next) + 1 }];
    }),
  );
}

/** Whether the panels, in the order they are read, only follow each other: then a wider grid may hold them otherwise. */
export function flows(panels: readonly Panel[]): boolean {
  let x = 0;
  let row = 0;
  const lines = linesOf(panels);
  return panels.every(({ id, grid }) => {
    if (row === 0 || x + grid.w > GRID_COLUMNS) {
      x = 0;
      row += 1;
    }
    const at = lines.get(id);
    const here = grid.x === x && at?.from === row && at.to === row + 1;
    x += grid.w;
    return here;
  });
}

/** These panels one after the other from the left; one that does not fit starts the next row. `rows`: how many it takes. */
function inRows(panels: readonly Raw[]): { panels: Raw[]; rows: number } {
  let x = 0;
  let y = 0;
  let tallest = 0;
  const next = panels.map((panel) => {
    const { w, h } = readGrid(panel.grid);
    if (x + w > GRID_COLUMNS) {
      x = 0;
      y += tallest;
      tallest = 0;
    }
    const grid = { ...(typeof panel.grid === "object" ? panel.grid : {}), x, y, w, h };
    x += w;
    tallest = Math.max(tallest, h);
    return same(panel.grid, grid) ? panel : { ...panel, grid };
  });
  return { panels: next, rows: y + tallest };
}

/** The document with these panels laid out in rows. */
function laidOut(doc: Raw, panels: readonly Raw[]): Raw {
  const next = inRows(panels);
  // One row for each panel would pass the last row only with heights another client wrote: then nothing moves.
  return next.rows > MAX_ROWS ? doc : { ...doc, panels: next.panels };
}

const idsOf = (panels: readonly Raw[]) => panels.map((p) => p.id);

/** The document with a panel at another place in the order (0 is the first). The same document when nothing moves. */
export function moveTo(doc: Raw, id: string, to: number): Raw {
  const panels = inOrder(doc);
  const from = idsOf(panels).indexOf(id);
  const at = Math.min(panels.length - 1, Math.max(0, to));
  if (from < 0 || from === at) return doc;
  const [panel] = panels.splice(from, 1);
  if (panel) panels.splice(at, 0, panel);
  return laidOut(doc, panels);
}

/** The document with a panel this many of the 12 columns wide. */
export function setWidth(doc: Raw, id: string, width: number): Raw {
  const w = Math.min(GRID_COLUMNS, Math.max(LEAST_WIDTH, Math.round(width)));
  const panels = inOrder(doc);
  const panel = panels.find((p) => p.id === id);
  if (!panel || readGrid(panel.grid).w === w) return doc;
  return laidOut(
    doc,
    // From the first column, or the reading would cut the width at the right edge.
    panels.map((p) => (p === panel ? { ...p, grid: { ...(p.grid as Raw), x: 0, w } } : p)),
  );
}

/** The document without a panel. Rows that only follow each other close its hole; cells somebody placed stay. */
export function without(doc: Raw, id: string): Raw {
  const panels = inOrder(doc);
  const rest = panels.filter((p) => p.id !== id);
  const closed = inRows(rest);
  const flows = inRows(panels).panels.every((p, i) => p === panels[i]);
  return { ...doc, panels: flows && closed.rows <= MAX_ROWS ? closed.panels : rest };
}

/**
 * The document with a panel at the end, under its own id: beside the last one where that is free, else in a row of its
 * own under all of them. No other panel moves. Null when there is no room.
 */
export function append(doc: Raw, panel: Raw): Raw | null {
  const panels = inOrder(doc);
  if (panels.length >= MAX_PANELS || idsOf(panels).includes(panel.id)) return null;
  const held = panels.map((p) => readGrid(p.grid));
  const { w, h } = readGrid(panel.grid);
  const last = held.at(-1);
  const beside = { x: last ? last.x + last.w : 0, y: last?.y ?? 0, w, h };
  const free = beside.x + w <= GRID_COLUMNS && !held.some((g) => overlap(g, beside));
  const at = free ? beside : { x: 0, y: Math.max(0, ...held.map((g) => g.y + g.h)), w, h };
  if (at.y + h > MAX_ROWS) return null;
  return { ...doc, panels: [...panels, { ...panel, grid: { ...(panel.grid as Raw), ...at } }] };
}

/** The same with a new panel, and its id. `taken`: ids that are not in the document but may come back. */
export function appendNew(
  doc: Raw,
  panel: { title: string; source: Source; viz: Viz },
  taken: readonly unknown[] = [],
): { doc: Raw; id: string } | null {
  const id = freeName("panel", [...idsOf(inOrder(doc)), ...taken]);
  const next = append(doc, { id, ...panel, grid: { x: 0, y: 0, ...SIZES[panel.viz.type] } });
  return next && { doc: next, id };
}

/** Whether these widths fill every row of `columns` to its end: only then is a wider grid without a hole. */
export function fills(widths: readonly number[], columns: number): boolean {
  let x = 0;
  for (const w of widths) {
    if (x + w > columns) return false;
    x = (x + w) % columns;
  }
  return widths.length > 0 && x === 0;
}

/**
 * Where a dragged panel goes when the pointer is over another: after it once the pointer is past its middle, before
 * it otherwise. `from` and `over` are places in the order.
 */
export function dropAt(from: number, over: number, past: boolean): number {
  const to = past ? over + 1 : over;
  return to > from ? to - 1 : to;
}
