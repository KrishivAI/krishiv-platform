// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// CSV files made in the browser.

/** One cell of text. A spreadsheet runs a cell that starts like a formula, so such a name gets a `'` before it. */
export function textCell(text: string): string {
  const safe = /^\s*[=+\-@\t\r]/.test(text) ? `'${text}` : text;
  return /[",\r\n]/.test(safe) ? `"${safe.replaceAll('"', '""')}"` : safe;
}

/** The lines of cells as a file's text. The mark at the start tells spreadsheets that it is UTF-8. */
export const csvText = (lines: readonly (readonly string[])[]): string =>
  `\uFEFF${lines.map((l) => l.join(",")).join("\r\n")}\r\n`;

/** Hands the person a file. */
export function saveCsv(text: string, name: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}
