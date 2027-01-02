// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Replication slots: what the last check of one means, and the tables of a setup script. The lines
// of the figures are those of the server's `slots/assess.rs`; a change there belongs here too. Alerts that need more than
// the figures come from the server.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { dataBytes } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/livechanges.ts";
import { everyPage } from "#lib/tokens/sources.ts";
import { catalogKeys as keys } from "./keys.ts";

export type Slot = components["schemas"]["CdcSlot"];
export type CdcTable = components["schemas"]["CdcTable"];

/** How often the server checks a slot, so also how often a page that shows them reads them again. */
export const CHECK_EVERY_MS = 60_000;
/** Three checks and half of one for a late check: a slot not checked for longer is not seen. */
const UNSEEN_MS = 210_000;
const GIB = 2 ** 30;
const MINUTE = 60;
const HOUR = 60 * MINUTE;

/** Every slot of one connection. The list is the workspace's: a connection has a few. */
export const slotsQuery = (ws: string, con: string) => ({
  queryKey: keys.slots(ws),
  queryFn: () =>
    everyPage(async (query) =>
      body(
        await api.GET("/api/v1/w/{ws}/cdc/slots", {
          params: { path: { ws }, query },
        }),
      ),
    ),
  select: (all: Slot[]) => all.filter((s) => s.connection_id === con),
});

/** What is wrong with the log that a slot holds back. */
export type Alert =
  | { kind: "lost"; tone: "err" }
  | { kind: "room"; tone: "err" | "warn"; bytes: number; seconds: number | undefined }
  | { kind: "no_limit"; tone: "err" | "warn"; bytes: number };

export function alertOf(s: Slot): Alert | undefined {
  // The server also finds that the slot itself is gone or cut off, which no figure says: in its state or as an alert.
  if (s.state === "lost" || s.wal_status === "lost" || s.alerts?.some((a) => a.kind === "lost"))
    return { kind: "lost", tone: "err" };
  const kept = s.retained_wal_bytes;
  const bound = s.wal_bound;
  if (bound == null) {
    if (kept == null || kept <= 10 * GIB) return undefined;
    return { kind: "no_limit", tone: kept > 40 * GIB ? "err" : "warn", bytes: kept };
  }
  if (s.safe_wal_size == null && kept == null) return undefined;
  const bytes = Math.max(0, s.safe_wal_size ?? bound - (kept ?? 0));
  const seconds = s.wal_rate ? Math.floor(bytes / s.wal_rate) : undefined;
  const under = (share: number, time: number) =>
    bytes === 0 || bytes < bound * share || (seconds !== undefined && seconds < time);
  if (s.wal_status === "unreserved" || under(0.25, 30 * MINUTE)) return { kind: "room", tone: "err", bytes, seconds };
  if (under(0.5, 2 * HOUR)) return { kind: "room", tone: "warn", bytes, seconds };
  return undefined;
}

/** The last check is too old, or did not get an answer: what the slot's figures say was true then. */
export const unseen = (s: Slot, now: number): boolean =>
  s.checked_at != null && (now - Date.parse(s.checked_at) >= UNSEEN_MS || !!s.last_check_error);

/** `25 minutes`, `1 hour`: rounded down, so that nobody counts on time that is not there. */
const timeText = (seconds: number): string =>
  seconds < HOUR ? m.minutes({ count: Math.floor(seconds / MINUTE) }) : m.hours({ count: Math.floor(seconds / HOUR) });
/** Past this the time at the present pace says nothing that the bytes do not. */
const LONG = 48 * HOUR;

function alertText(a: Alert, locale: string): string {
  if (a.kind === "lost") return m.lost();
  const bytes = dataBytes(a.bytes, locale);
  if (a.kind === "no_limit") return m.noLimit({ bytes });
  if (a.bytes === 0) return m.roomNone();
  if (a.seconds === undefined || a.seconds >= LONG) return m.roomLeft({ bytes });
  return m.roomLeftTime({ bytes, time: timeText(a.seconds) });
}

/** Why Krishiv lost control of a slot it made, and whether it goes on by itself. */
function orphanText(s: Slot): string {
  switch (s.orphan_cause) {
    case "unreachable":
      return m.orphanUnreachable();
    case "in_use":
      return m.orphanInUse();
    case "check_refused":
      return m.orphanDiffers();
    case "not_ours":
      return m.orphanNotOurs();
    default:
      return m.orphanOther({ cause: s.orphan_cause ?? s.state });
  }
}

/** The server's alerts that the slot's own figures, read here, do not say already. */
const FROM_FIGURES: readonly string[] = ["lost", "room_left", "unbounded", "unseen"];
const reported = (s: Slot, when: (at: string) => string): string[] =>
  (s.alerts ?? [])
    .filter((a) => !FROM_FIGURES.includes(a.kind))
    .map((a) =>
      a.kind === "inactive" && a.since
        ? m.inactive({ when: when(a.since) })
        : a.kind === "not_created"
          ? m.notCreated()
          : m.alertOther({ kind: a.kind }),
    );

/** A slot that Krishiv made and could not drop: a person ends it. */
export const orphaned = (s: Slot): boolean => s.origin !== "watched" && s.state === "orphaned";

/**
 * A slot's row: its tone, and what is said of it, the worst first. A slot that was not just seen is never shown as well:
 * the row says when it was.
 */
export function slotRow(
  s: Slot,
  now: number,
  locale: string,
  when: (at: string) => string,
): { tone: "err" | "warn" | undefined; says: string[] } {
  const alert = alertOf(s);
  const lost = alert?.kind === "lost";
  const left = orphaned(s);
  // The state is that of Krishiv's own record, which can still say `active` of a slot that is gone.
  const ours = s.origin === "watched" || left ? [] : [m.ours(), ...(lost ? [] : [s.state])];
  const failed = s.last_check_error ? [m.checkFailed({ reason: s.last_check_error })] : [];
  const told = [...(left ? [orphanText(s)] : []), ...reported(s, when)];
  const warns = told.length || failed.length ? "warn" : undefined;
  if (s.checked_at == null && !lost) return { tone: warns, says: [...told, m.never(), ...failed, ...ours] };
  const old = unseen(s, now);
  const silent = lost || s.alerts?.some((a) => a.kind === "inactive");
  const reader = s.active == null || silent ? [] : [s.active ? m.reader() : m.noReader()];
  const kept =
    alert || s.retained_wal_bytes == null ? [] : [m.kept({ bytes: dataBytes(s.retained_wal_bytes, locale) })];
  return {
    tone: alert?.tone ?? (old ? "warn" : warns),
    says: [
      ...(alert ? [alertText(alert, locale)] : []),
      ...told,
      ...(old && s.checked_at != null ? [m.asOf({ when: when(s.checked_at) })] : []),
      ...failed,
      ...reader,
      ...kept,
      ...ours,
    ],
  };
}

export const slotNameOk = (name: string): boolean => /^[a-z0-9_]{1,63}$/.test(name);

const MAX_TABLES = 1000;
const PART = String.raw`("(?:[^"]|"")+"|[^".\s]+)`;
const TABLE = new RegExp(String.raw`^${PART}(?:\.${PART})?$`);
const bare = (part: string): string => (part.startsWith('"') ? part.slice(1, -1).replaceAll('""', '"') : part);

/** The tables of a setup script, one on each line, or what is wrong with them. A name keeps its case: the server
 *  takes it as the database stores it. */
export function readTables(text: string): { tables: CdcTable[]; problem?: string } {
  const tables = new Map<string, CdcTable>();
  for (const [i, line] of text.split("\n").entries()) {
    const typed = line.trim().replace(/[,;]$/, "");
    if (typed === "") continue;
    const [, first, second] = TABLE.exec(typed) ?? [];
    if (first === undefined) return { tables: [], problem: m.tablesBad({ line: i + 1 }) };
    const table =
      second === undefined ? { schema: "public", table: bare(first) } : { schema: bare(first), table: bare(second) };
    tables.set(JSON.stringify([table.schema, table.table]), table);
  }
  if (tables.size === 0) return { tables: [], problem: m.tablesNeed() };
  if (tables.size > MAX_TABLES) return { tables: [], problem: m.tablesMany() };
  return { tables: [...tables.values()] };
}
