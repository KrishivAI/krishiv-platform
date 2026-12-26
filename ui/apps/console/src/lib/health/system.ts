// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the System health page shows of the install's health answer: a part's name, its reason as a sentence, its
// figures in their units and the server's advice with its commands marked. The server's lists are open, so a name this
// console does not know is shown as it is, never dropped. Pure functions, so every case is tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import { dataBytes, durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/system.ts";
import { reasonText, type Part } from "./model.ts";

export type SystemHealth = components["schemas"]["SystemHealthBody"];

const PARTS: Record<string, () => string> = {
  database: m.partDatabase,
  storage: m.partStorage,
  signing_key: m.partSigningKey,
  collector: m.partCollector,
  disk: m.partDisk,
  backup: m.partBackup,
};

const REASONS: Record<string, () => string> = {
  slow: m.reasonSlow,
  pool_full: m.reasonPoolFull,
  migrations_behind: m.reasonMigrationsBehind,
  binary_too_old: m.reasonBinaryTooOld,
  not_writable: m.reasonNotWritable,
  not_a_folder: m.reasonNotAFolder,
  replaced: m.reasonReplaced,
  full: m.reasonFull,
  not_configured: m.reasonNotConfigured,
  renewal_due: m.reasonRenewalDue,
  expired: m.reasonExpired,
  not_installed: m.reasonNotInstalled,
  not_running: m.reasonNotRunning,
  low: m.reasonLow,
  very_low: m.reasonVeryLow,
};

/** What a shared reason means for the backups: their own sentences, as the shared ones are about statements or settings. */
const BACKUP_REASONS: Record<string, () => string> = {
  not_configured: m.reasonBackupNotConfigured,
  not_running: m.reasonBackupNotRunning,
  failures: m.reasonBackupFailures,
  overdue: m.reasonOverdue,
  kit_outdated: m.reasonKitOutdated,
};

/** Own keys only: a part the server names `constructor` is not a function of this table. */
const known = (table: Record<string, () => string>, key: string) =>
  Object.hasOwn(table, key) ? table[key]?.() : undefined;

export const systemPart = (part: string): string => known(PARTS, part) ?? part;

const ORDER = ["failing", "attention"];

/** The parts that did not pass: failed first, then those that need attention, then those that could not be read. */
export const needLook = <P extends Pick<Part, "state">>(parts: readonly P[]): P[] => {
  const rank = (p: P) => {
    const at = ORDER.indexOf(p.state);
    return at === -1 ? ORDER.length : at;
  };
  return parts.filter((p) => p.state !== "ok").sort((a, b) => rank(a) - rank(b));
};

/** Why a part is in its state; the reasons every health page shares come from the Monitoring page's list. */
export const systemReason = (p: Partial<Pick<Part, "part">> & Pick<Part, "reason" | "counts">): string | undefined =>
  (p.reason
    ? ((p.part === "backup" ? known(BACKUP_REASONS, p.reason) : undefined) ?? known(REASONS, p.reason))
    : undefined) ?? reasonText(p);

/** `12 days`, `5 hours`, `1 minute`: whole units, rounded down, so a key never seems to last longer than it does. */
export function spanText(seconds: number, locale?: string): string {
  const s = Math.abs(seconds);
  const [value, unit] = s >= 86_400 ? [s / 86_400, "day"] : s >= 3600 ? [s / 3600, "hour"] : [s / 60, "minute"];
  return new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long" }).format(Math.floor(value));
}

export interface Figure {
  key: string;
  name: string;
  value: string;
}

/** A part's figures in the order they are read, each in its unit; an unknown one last, as a plain number. A part that
 * could not be read has none, whatever the answer holds: a zero there would be a lie. */
export function figures(p: Pick<Part, "state" | "counts">, locale?: string): Figure[] {
  if (p.state === "unavailable") return [];
  const left = new Map(Object.entries(p.counts ?? {}));
  const number = new Intl.NumberFormat(locale);
  const rows: Figure[] = [];
  const take = (key: string, row: (n: number) => Omit<Figure, "key">) => {
    const n = left.get(key);
    if (n === undefined) return;
    left.delete(key);
    rows.push({ key, ...row(n) });
  };
  take("answer_ms", (n) => ({ name: m.figureAnswer(), value: durationText(n, locale) }));
  const [size, idle, max] = [left.get("app_pool_size"), left.get("app_pool_idle"), left.get("app_pool_max")];
  if (size !== undefined && idle !== undefined && max !== undefined) {
    for (const key of ["app_pool_size", "app_pool_idle", "app_pool_max"]) left.delete(key);
    // The two are read one after the other, so idle can be ahead of size for a moment.
    const used = number.format(Math.max(0, size - idle));
    rows.push({
      key: "app_pool",
      name: m.figureConnections(),
      value: m.figureConnectionsValue({ used, max: number.format(max) }),
    });
  }
  take("seconds_left", (n) =>
    n < 0
      ? { name: m.figureKeyEnded(), value: m.figureKeyEndedValue({ time: spanText(n, locale) }) }
      : { name: m.figureKeyLeft(), value: spanText(n, locale) },
  );
  take("free_bytes", (n) => ({ name: m.figureFree(), value: dataBytes(n, locale) }));
  take("free_percent", (n) => ({
    name: m.figureFreePercent(),
    value: new Intl.NumberFormat(locale, { style: "percent" }).format(n / 100),
  }));
  take("delay_seconds", (n) => ({ name: m.figureDelay(), value: durationText(n * 1000, locale) }));
  take("tasks", (n) => ({ name: m.figureTasks(), value: number.format(n) }));
  take("members", (n) => ({ name: m.figureMembers(), value: number.format(n) }));
  for (const [key, n] of [...left].sort(([a], [b]) => a.localeCompare(b)))
    rows.push({ key, name: key, value: number.format(n) });
  return rows;
}

/** Says whether the install is ready, and the cause on standard error: run in the install folder on the machine itself. */
export const STATUS_COMMAND = "docker compose exec platformd platformd status --json --form compose";
