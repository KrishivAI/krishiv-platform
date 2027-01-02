// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What Krishiv found by itself on the tables: a load that is late, that lost most of the rows, or that is far smaller
// than usual. Each finding is a row of Activity. It names its table by the id only; the name is read by itself.
import type { CatalogObject } from "#lib/catalog/queries.ts";
import { addressOf } from "#lib/catalog/address.ts";
import { nameParts } from "#lib/catalog/objects.ts";
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/activity-tables.ts";
import { longText } from "#lib/jobs/when.ts";
import type { Row } from "./rows.ts";

export type AlertEvent = components["schemas"]["AlertEventItem"];
type EventPage = { items: AlertEvent[]; next_page_token?: string | null };

const PAGE_SIZE = 50;

/** The events of the workspace, newest first. Those of the alerts are in it too. */
export const eventsQuery = (ws: string) => ({
  queryKey: ["w", ws, "alert-event", "list"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<EventPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/alert-events", {
        params: { path: { ws }, query: { page_size: PAGE_SIZE, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: EventPage) => last.next_page_token ?? undefined,
});

/** Only the findings on tables: an alert has a row of its own, which says how it is now. */
export const ofTable = (e: AlertEvent): boolean => e.subject_kind === "table";

/** How far back the events are read, those of the alerts too: a page without a finding has been read all the same. */
export const firedFrom = (read: readonly AlertEvent[]): number =>
  read.length > 0 ? Math.min(...read.map((e) => Date.parse(e.fired_at) || 0)) : 0;

/** The tables whose names the rows need, each once. */
export const tablesOf = (events: readonly AlertEvent[]): string[] => [
  ...new Set(events.flatMap((e) => (ofTable(e) && e.subject_id ? [e.subject_id] : []))),
];

const DAY = 86_400_000;

/** "1 hour", and days where hours are too many to picture: a table may be loaded once a week. */
function everyText(seconds: number, locale?: string): string {
  const ms = seconds * 1000;
  if (ms < 2 * DAY) return longText(ms, locale);
  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit: "day",
    unitDisplay: "long",
    maximumFractionDigits: 0,
  }).format(ms / DAY);
}

/** A finding in words. Its numbers are left out for whoever may not read the table's data. */
function found(e: AlertEvent, locale?: string): string {
  const figures = (e.figures ?? {}) as Record<string, unknown>;
  const number = (key: string): number | undefined => {
    const n = figures[key];
    return typeof n === "number" && Number.isFinite(n) ? n : undefined;
  };
  const count = (n: number) => new Intl.NumberFormat(locale).format(n);
  switch (e.kind) {
    case "table_late": {
      const every = number("median_interval_seconds");
      return every ? m.late({ time: everyText(every, locale) }) : m.lateOnly();
    }
    case "table_volume_drop": {
      const before = number("rows_before");
      const after = number("rows_after");
      return before !== undefined && after !== undefined
        ? m.drop({ before: count(before), after: count(after) })
        : m.dropOnly();
    }
    case "table_small_load": {
      const rows = number("appended_rows");
      const usual = number("median_appended_rows");
      return rows !== undefined && usual !== undefined
        ? m.small({ rows: count(rows), usual: count(usual) })
        : m.smallOnly();
    }
    default:
      // A rule this console does not know is still a finding: it says its own name.
      return e.rule_name || e.kind.replaceAll("_", " ");
  }
}

/** `table`: the table's read, once it is there. */
export function tableRow(e: AlertEvent, table: CatalogObject | undefined, ws: string, locale?: string): Row {
  const open = !e.resolved_at;
  const line = found(e, locale);
  const at = Date.parse(e.fired_at);
  return {
    kind: "table",
    id: String(e.id),
    at: Number.isFinite(at) ? at : 0,
    icon: "bell",
    ...(open ? { tone: "warn" as const } : {}),
    name: e.subject_hidden ? m.hidden() : (table?.name ?? m.unnamed()),
    line: open ? line : m.over({ line }),
    bad: open,
    ...(table ? { href: addressOf(ws, ...nameParts(table.full_name)), words: table.full_name } : {}),
  };
}
