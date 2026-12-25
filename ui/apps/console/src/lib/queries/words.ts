// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words of a query's row: its text cut for a list, its source with the name, and the list's foot line. Apart from
// the model, because the Queries page loads its lists after its filters.
import * as m from "#lib/i18n/gen/queries.ts";
import { sourceWord, type QuerySource, type TimeWindow } from "#lib/queries/model.ts";

/** The first line of the text that holds anything, a leading comment included (it is often the query's name). */
export function firstLine(text: string): string {
  return (
    text
      .split("\n")
      .map((l) => l.trim())
      .find((l) => l !== "") ?? ""
  );
}

/** The longest query text a list shows: it wraps there, and the query's own page has all of it. */
const LIST_TEXT = 120;

/** `firstLine`, cut for a list. */
export function listText(text: string): string {
  const line = [...firstLine(text)];
  return line.length > LIST_TEXT ? `${line.slice(0, LIST_TEXT - 1).join("")}…` : line.join("");
}

/** `Job run nightly-stats #212`, `BI tool JDBC`: the source in words, its name after it. */
export function sourceText(source: QuerySource, name?: string | null): string {
  const word = sourceWord(source);
  return name ? m.sourceNamed({ source: word, name }) : word;
}

/** `UTC+01:00`: the zone the page's times are in, from the browser. */
export function zoneText(at: number): string {
  const minutes = -new Date(at).getTimezoneOffset();
  const sign = minutes < 0 ? "-" : "+";
  const abs = Math.abs(minutes);
  const hh = String(Math.floor(abs / 60)).padStart(2, "0");
  const mm = String(abs % 60).padStart(2, "0");
  return `UTC${sign}${hh}:${mm}`;
}

const WINDOW_WORD: Record<TimeWindow, () => string> = {
  "1h": m.windowHour,
  "24h": m.windowDay,
  "7d": m.windowWeek,
  "30d": m.windowMonth,
};

/** `last 24 hours`: the window in the list's foot line. */
export function windowWord(t: TimeWindow): string {
  return WINDOW_WORD[t]();
}
