// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Usage page's answer as a CSV file.
import * as m from "#lib/i18n/gen/usage.ts";
import { figureOf, measuresOf, measureWord, type GroupKey, type Measure, type Row, type UsageBody } from "./model.ts";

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
    [group.charAt(0).toLocaleUpperCase() + group.slice(1), m.csvId(), ...measures.map(header)].map(textCell),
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
