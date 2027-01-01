// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The records of a search as a CSV file. The server has no such file, so the console reads the pages one after another.
import { csvText, textCell } from "#lib/csv.ts";
import * as m from "#lib/i18n/gen/audit.ts";
import type { AuditEntry, AuditPage } from "./model.ts";

// The page loads this file when a person asks for the download, and what saves it comes along.
export { saveCsv } from "#lib/csv.ts";

/** Each page read leaves an audit record itself, so they are as large as the server gives. */
export const CSV_PAGE = 1_000;
export const CSV_MOST = 10_000;

/** Every record of a search, newest first, up to `CSV_MOST`; `partial` where there are more. */
export async function allRecords(
  read: (page_token: string | undefined) => Promise<AuditPage>,
  most = CSV_MOST,
): Promise<{ items: AuditEntry[]; partial: boolean }> {
  const items: AuditEntry[] = [];
  let next: string | undefined;
  do {
    const page = await read(next);
    items.push(...page.items);
    next = page.next_page_token || undefined;
  } while (next && items.length < most);
  return { items: items.slice(0, most), partial: next !== undefined || items.length > most };
}

export function csvOf(items: readonly AuditEntry[], names: ReadonlyMap<string, string>): string {
  const head = [
    m.csvTime(),
    m.who(),
    m.csvPersonId(),
    m.csvAgent(),
    m.csvAction(),
    m.csvObjectKind(),
    m.csvObject(),
    m.csvObjectId(),
    m.result(),
    m.reason(),
    m.repeated(),
    m.clientIp(),
    m.userAgent(),
    m.changes(),
    m.recordId(),
  ];
  const line = (e: AuditEntry) => [
    e.at,
    e.principal?.name || names.get(e.principal?.id ?? "") || "",
    e.principal?.id ?? "",
    e.actor?.name || e.actor?.id || "",
    e.action,
    e.object?.kind ?? "",
    e.object?.name || names.get(e.object?.id ?? "") || "",
    e.object?.id ?? "",
    e.outcome,
    e.reason_class ?? "",
    String(e.repeat_count ?? 1),
    e.client_ip ?? "",
    e.user_agent ?? "",
    e.changes.length > 0 ? JSON.stringify(e.changes) : "",
    e.id,
  ];
  return csvText([head, ...items.map(line)].map((cells) => cells.map(textCell)));
}

/** `audit-acme-2026-11-21-2026-11-28.csv`; `-partial` at the end when there are more records. */
export const csvName = (scope: string, from: string, to: string, partial: boolean): string =>
  `audit-${scope.replace("/", "")}-${from.slice(0, 10)}-${to.slice(0, 10)}${partial ? "-partial" : ""}.csv`;
