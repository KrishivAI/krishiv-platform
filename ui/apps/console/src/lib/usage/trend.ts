// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Usage page makes of its rows: which one grew most in a week, each row's share of the highest, and the file
// the Download button writes.
import * as m from "#lib/i18n/gen/usage.ts";
import {
  figureOf,
  measuresOf,
  measureWord,
  rowsOf,
  type GroupKey,
  type Measure,
  type Row,
  type UsageBody,
} from "./model.ts";

const DAY_MS = 86_400_000;

/** The last seven whole UTC days and the seven before them. Today is left out: it is not over. */
export function weeksOf(now: number): { last: { from: string; to: string }; before: { from: string; to: string } } {
  const today = Math.floor(now / DAY_MS) * DAY_MS;
  const week = (end: number) => ({
    from: new Date(end - 7 * DAY_MS).toISOString(),
    to: new Date(end).toISOString(),
  });
  return { last: week(today), before: week(today - 7 * DAY_MS) };
}

/** What the two weeks are compared by: the page's group where its rows can grow by themselves, else by compute. */
export const driverGroup = (by: GroupKey): GroupKey =>
  by === "person" || by === "agent" || by === "job" ? by : "compute";

export type Driver = { row: Row; measure: "cost" | "core"; rise: number };

/** The row that grew most, by cost where both weeks have a whole one, else by core hours. Nothing while either week
 * is missing a size or rows, as the difference would then not be real, nothing when the week before had no use to
 * compare with, and nothing for a rise under a twentieth of it. */
export function driverOf(last: UsageBody, before: UsageBody, by: GroupKey, locale?: string): Driver | undefined {
  if (last.truncated || before.truncated) return undefined;
  const both = [last, before];
  const cores = both.every((u) => u.totals.core_hours != null && u.cores_missing_sizes.length === 0);
  if (!cores) return undefined;
  const measure = both.every((u) => u.totals.cost != null && u.cost_missing_sizes.length === 0) ? "cost" : "core";
  const total = (measure === "cost" ? before.totals.cost : before.totals.core_hours) ?? 0;
  if (total <= 0) return undefined;
  const was = new Map(rowsOf(before.groups, by, locale).map((r) => [r.key, figureOf(r.figures, measure) ?? 0]));
  let top: Driver | undefined;
  for (const row of rowsOf(last.groups, by, locale)) {
    if (!row.known || row.figures.kind !== "value") continue;
    const rise = (figureOf(row.figures, measure) ?? 0) - (was.get(row.key) ?? 0);
    if (rise > (top?.rise ?? 0)) top = { row, measure, rise };
  }
  return top && top.rise * 20 >= total ? top : undefined;
}

/** The highest figure among the rows that name something; 0 when there is none. */
export const highest = (rows: readonly Row[], measure: Measure): number =>
  rows.reduce((max, r) => (r.figures.kind === "value" ? Math.max(max, figureOf(r.figures, measure) ?? 0) : max), 0);

/** A row's part of the highest, 0 to 100. A row that is no value (free time, "other") and one without a figure have
 * none. */
export function shareOf(r: Row, measure: Measure, max: number): number | undefined {
  const value = figureOf(r.figures, measure);
  return r.figures.kind !== "value" || value === null || max <= 0 ? undefined : Math.round((value * 100) / max);
}

/** One cell of text. A spreadsheet runs a cell that starts like a formula, so such a name gets a `'` before it. */
function textCell(text: string): string {
  const safe = /^\s*[=+\-@\t\r]/.test(text) ? `'${text}` : text;
  return /[",\r\n]/.test(safe) ? `"${safe.replaceAll('"', '""')}"` : safe;
}

/** The unit is in the header, as the file has plain numbers. */
function header(x: Measure): string {
  if (x === "time" || x === "cpu") return m.csvSeconds({ name: measureWord(x) });
  return x === "read" ? m.csvBytes({ name: measureWord(x) }) : measureWord(x);
}

/** The rows as a CSV file: the name, the id where there is one, and every figure of the answer as a plain number. */
export function csvOf(rows: readonly Row[], group: string, u: UsageBody): string {
  const measures = measuresOf(u);
  const cell = (r: Row, x: Measure) => {
    const value = figureOf(r.figures, x);
    if (value === null) return "";
    return String(x === "time" || x === "cpu" ? value / 1e9 : value);
  };
  const lines = [
    [group, m.csvId(), ...measures.map(header)].map(textCell),
    ...rows.map((r) => [
      textCell(r.name),
      textCell(r.known && r.key.startsWith("=") ? r.key.slice(1) : ""),
      ...measures.map((x) => cell(r, x)),
    ]),
  ];
  // The mark at the start tells spreadsheets that the file is UTF-8.
  return `\uFEFF${lines.map((l) => l.join(",")).join("\r\n")}\r\n`;
}

/** `usage-acme-tag-team-2026-11-01-2026-11-28.csv`; `-partial` at the end when the server left rows out. */
export const csvName = (ws: string, by: GroupKey, u: UsageBody): string =>
  `usage-${ws}-${by.replace(":", "-")}-${u.from.slice(0, 10)}-${u.to.slice(0, 10)}${u.truncated ? "-partial" : ""}.csv`;
