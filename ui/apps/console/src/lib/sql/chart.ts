// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The chart of a query's result: which columns it draws, and as lines or bars. The drawing is the dashboards'.
import { chartData, MOST, type ChartData, type Column, type Rows } from "#lib/dashboards/rows.ts";
import { isNumeric } from "./cells.ts";

/** The columns the person chose; an empty name leaves the choice to the page. */
export type Picked = { x: string; y: string };
export type ResultChart = {
  x: string;
  y: string;
  /** Lines over a time or a number, bars over names. */
  lines: boolean;
  data: ChartData;
  /** The rows drawn, when the result has more. */
  first: number | null;
};

/** The columns that can be a chart's value: the numbers that are not across, each name once. */
export function valuesFor(columns: readonly Column[], x: string): string[] {
  return names(columns.filter((c) => isNumeric(c.type) && c.name !== x));
}

/** A column's name can repeat in a result; the first one is the one drawn. */
export function names(columns: readonly Column[]): string[] {
  return [...new Set(columns.map((c) => c.name))];
}

/** The chart of the rows read so far; null when the result has no number to draw against another column. */
export function resultChart(r: Rows, picked: Picked): ResultChart | null {
  const has = (x: string) => valuesFor(r.columns, x).length > 0;
  const guess = r.columns.find((c) => !isNumeric(c.type) && has(c.name)) ?? r.columns.find((c) => has(c.name));
  const across = r.columns.find((c) => c.name === picked.x && has(c.name)) ?? guess;
  if (!across) return null;
  const x = across.name;
  const values = valuesFor(r.columns, x);
  const y = values.includes(picked.y) ? picked.y : (values[0] ?? "");
  // One point makes no line.
  const lines = r.rows.length > 1 && (/^(date|timestamp)/i.test(across.type) || isNumeric(across.type));
  const most = lines ? MOST.line : MOST.bar;
  const rows = r.rows.slice(0, most);
  const data = chartData({ ...r, rows }, x, [y], lines);
  if ("missing" in data) return null;
  return { x, y, lines, data, first: r.more || r.rows.length > most ? rows.length : null };
}
