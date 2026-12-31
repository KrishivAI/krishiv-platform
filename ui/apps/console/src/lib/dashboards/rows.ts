// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A panel's result as the shapes the charts draw: one number with the one before it, or series over a column.
import type { components } from "#lib/api/schema.gen.ts";
import { cellText, isNumeric, type Cell } from "#lib/sql/cells.ts";

export type Column = components["schemas"]["ResultColumn"];
export type Rows = { columns: Column[]; rows: Cell[][]; more: boolean };

/** Series a chart has a colour for; the table view has the rest. */
export const MAX_SERIES = 8;
/** Bars a chart draws; more cannot be read. */
export const MAX_BARS = 50;

/** The most rows each form reads: a number its two, a bar chart its bars over time, a table what the page draws. */
export const MOST = { number: 2, bar: 400, line: 5_000, table: 200, text: 0, unknown: 0 } as const;

/** A value as a number; the engine sends 64-bit integers and decimals as text. Null for anything else. */
export function numberOf(cell: Cell): number | null {
  const n = typeof cell === "number" ? cell : typeof cell === "string" && cell.trim() !== "" ? Number(cell) : NaN;
  return Number.isFinite(n) ? n : null;
}

/** A column's place by name, as Spark finds it: exactly, else without regard to case. -1 when there is none. */
export function columnIndex(columns: readonly Column[], name: string): number {
  const exact = columns.findIndex((c) => c.name === name);
  return exact >= 0 ? exact : columns.findIndex((c) => c.name.toLowerCase() === name.toLowerCase());
}

/**
 * A date or timestamp as milliseconds of its own wall clock: an offset at the end is dropped, so that the chart
 * shows the same time as the table does and nothing moves to the browser's zone.
 */
export function wallTime(cell: Cell): number | null {
  const m =
    typeof cell === "string"
      ? /^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(\.\d+)?)?)?/.exec(cell)
      : null;
  if (!m) return null;
  const n = (i: number) => Number(m[i] ?? 0);
  // setUTCFullYear, not Date.UTC, which reads the years 0 to 99 as 1900 to 1999.
  const at = new Date(0).setUTCFullYear(n(1), n(2) - 1, n(3));
  const time = Date.UTC(1970, 0, 1, n(4), n(5), n(6), Math.trunc(n(7) * 1_000));
  return Number.isFinite(at) ? at + time : null;
}

export type NumberData = { value: number | null; text: string | null; before: number | null };

/** The first row's value, and the second row's as the period before it. Null when the column is not there. */
export function numberData(r: Rows, value: string): NumberData | "empty" | null {
  const at = columnIndex(r.columns, value);
  if (at < 0) return null;
  const first = r.rows[0];
  if (!first) return "empty";
  return {
    value: numberOf(first[at]),
    text: cellText(first[at]),
    before: r.rows.length === 2 && !r.more ? numberOf(r.rows[1]?.[at]) : null,
  };
}

/** How a value stands to the one before: a share, or the plain difference when the one before is zero. */
export function change(now: number, before: number): { way: "up" | "down" | "same"; share: number | null; by: number } {
  const by = now - before;
  return { way: by > 0 ? "up" : by < 0 ? "down" : "same", share: before === 0 ? null : by / Math.abs(before), by };
}

/**
 * Whether bars over a column stand upright in the order of time: it holds dates or times, and every row has one. A row
 * without has no place there, so with one the bars are named, and it is the bar `NULL`.
 */
export function overTime(r: Rows, name: string): boolean {
  const at = columnIndex(r.columns, name);
  return /^(date|timestamp)/i.test(r.columns[at]?.type ?? "") && r.rows.every((row) => wallTime(row[at]) !== null);
}

export type Axis = "time" | "number" | "name";
export type Series = { name: string; values: (number | null)[] };
export type ChartData = {
  axis: Axis;
  /** Whether the times have an hour of the day, or are dates only. */
  clock: boolean;
  /** The place of each row on the axis: a time, a number, or the row's own index. */
  at: number[];
  /** Each row's value of the x column as text. */
  names: string[];
  series: Series[];
  /** Series left out for want of a colour. */
  hidden: number;
};

/** The series of a line or bar chart; the missing column's name when the result lacks one. */
export function chartData(r: Rows, x: string, y: readonly string[], lines: boolean): ChartData | { missing: string } {
  const xAt = columnIndex(r.columns, x);
  if (xAt < 0) return { missing: x };
  const wanted: { name: string; at: number }[] = [];
  for (const name of y) {
    const at = columnIndex(r.columns, name);
    if (at < 0) return { missing: name };
    wanted.push({ name, at });
  }
  const type = r.columns[xAt]?.type ?? "";
  let axis: Axis = !lines ? "name" : /^(date|timestamp)/i.test(type) ? "time" : isNumeric(type) ? "number" : "name";
  const read = (row: Cell[]): number | null => (axis === "time" ? wallTime(row[xAt]) : numberOf(row[xAt]));
  let rows: { row: Cell[]; at: number }[] = r.rows.map((row, at) => ({ row, at }));
  if (axis !== "name") {
    // A row without a time has no place on the line.
    const placed = r.rows.flatMap((row) => {
      const at = read(row);
      return at === null ? [] : [{ row, at }];
    });
    if (placed.length > 0 || r.rows.length === 0) rows = placed.sort((a, b) => a.at - b.at);
    else axis = "name";
  }
  const shown = wanted.slice(0, MAX_SERIES);
  return {
    axis,
    clock: axis === "time" && rows.some((p) => p.at % 86_400_000 !== 0),
    at: rows.map((p) => p.at),
    names: rows.map((p) => cellText(p.row[xAt]) ?? "NULL"),
    series: shown.map((s) => ({ name: s.name, values: rows.map((p) => numberOf(p.row[s.at])) })),
    hidden: wanted.length - shown.length,
  };
}
