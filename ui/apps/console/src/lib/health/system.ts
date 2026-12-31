// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the System page shows of the install's health answer: a row for each part, what is wrong with one as a sentence,
// what to do about it, and its figures in their units. The server's lists are open, so a name this console does not know
// is shown as it is, never dropped. Pure functions, so every case is tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import { diskSize, durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/system.ts";
import type { IconName } from "#lib/ui/icons.ts";
import type { Part } from "./model.ts";
import { plainReason, stateView } from "./state.ts";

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
  timeout: m.reasonTimeout,
  error: m.reasonError,
};

/** What a shared reason means for one part, where the shared words would say something else. */
const OWN_REASONS: Record<string, () => string> = {
  "storage error": m.reasonStorageError,
  "backup not_configured": m.reasonBackupNotConfigured,
  "backup not_running": m.reasonBackupNotRunning,
  "backup failures": m.reasonBackupFailures,
  "backup overdue": m.reasonOverdue,
  "backup kit_outdated": m.reasonKitOutdated,
};

/** What a person does about it. The server's own advice names commands and settings: it is among the details. */
const WHAT_TO_DO: Record<string, () => string> = {
  "database slow": m.doSlow,
  "database pool_full": m.doPoolFull,
  "database migrations_behind": m.doFinishUpdate,
  "database binary_too_old": m.doFinishUpdate,
  "storage not_writable": m.doNotWritable,
  "storage not_a_folder": m.doNotAFolder,
  "storage replaced": m.doReplaced,
  "storage full": m.doMakeRoom,
  "storage error": m.doStorageError,
  "disk full": m.doMakeRoom,
  "disk low": m.doMakeRoom,
  "disk very_low": m.doMakeRoom,
  "signing_key renewal_due": m.doKey,
  "signing_key expired": m.doKey,
  "signing_key not_installed": m.doNotInstalled,
  "backup not_configured": m.doBackupSetUp,
  "backup not_running": m.doBackupWorker,
  "backup failures": m.doBackupFailures,
  "backup overdue": m.doBackupOverdue,
  "backup kit_outdated": m.doBackupKit,
};

/** Own keys only: a part the server names `constructor` is not a function of this table. */
const known = (table: Record<string, () => string>, key: string) =>
  Object.hasOwn(table, key) ? table[key]?.() : undefined;

export const systemPart = (part: string): string => known(PARTS, part) ?? part;

const RANK: Partial<Record<string, number>> = { failing: 0, attention: 1, ok: 3 };
/** Failed first, then what needs attention, then what is not known; what passed last. */
const rank = (state: string): number => RANK[state] ?? 2;

/** The parts something is wrong with, failed ones first. What could not be read is not one: its row says so. */
export const wrongParts = <P extends Pick<Part, "state">>(parts: readonly P[]): P[] =>
  parts.filter((p) => rank(p.state) < 2).sort((a, b) => rank(a.state) - rank(b.state));

/** Why a part is in its state, as a heading or a row's line says it: without a full stop. */
export const systemReason = (p: Partial<Pick<Part, "part">> & Pick<Part, "reason">): string | undefined =>
  (p.reason ? (known(OWN_REASONS, `${p.part} ${p.reason}`) ?? known(REASONS, p.reason)) : undefined) ??
  plainReason(p.reason);

/** What to do about a part something is wrong with. */
export const whatToDo = (p: Pick<Part, "part" | "reason">): string =>
  known(WHAT_TO_DO, `${p.part} ${p.reason}`) ?? m.doOther();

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
  take("free_bytes", (n) => ({ name: m.figureFree(), value: diskSize(n, locale) }));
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

/** The server renews the signing key by itself when less than this is left of it. */
const RENEW_LEFT_S = 30 * 86_400;

/** There is nothing to check, and nothing to do about it. */
const idle = (p: Pick<Part, "state" | "reason">) =>
  p.state === "unavailable" && (p.reason === "not_configured" || p.reason === "not_running");

export interface HealthRow {
  id: string;
  icon: IconName;
  tone?: "err" | "warn";
  name: string;
  line?: string;
  end?: string;
}

type Shown = Pick<Part, "part" | "state" | "reason" | "counts">;

/** The day of an instant, as the page writes days. */
type Day = (iso: string) => string;

/** What a row says of its part when the part has no figure of its own. */
const plainLine = (p: Shown): string | undefined =>
  p.state === "ok" ? m.works() : p.state === "unavailable" && !idle(p) ? stateView(p.state).word : systemReason(p);

function keyLine(p: Shown, checkedAt: string, day: Day, locale: string | undefined): string | undefined {
  const left = p.counts?.["seconds_left"];
  if (left === undefined || p.state === "unavailable") return plainLine(p);
  if (left < 0) return m.keyEnded({ time: spanText(left, locale) });
  if (p.state !== "ok" || left < RENEW_LEFT_S) return m.keyLeft({ time: spanText(left, locale) });
  return m.renews({ day: day(new Date(Date.parse(checkedAt) + (left - RENEW_LEFT_S) * 1000).toISOString()) });
}

function freeLine(p: Shown, locale: string | undefined): string | undefined {
  const [bytes, percent] = [p.counts?.["free_bytes"], p.counts?.["free_percent"]];
  if (bytes === undefined || percent === undefined || p.state === "unavailable") return undefined;
  const share = new Intl.NumberFormat(locale, { style: "percent" }).format(percent / 100);
  return m.freeOf({ size: diskSize(bytes, locale), share });
}

function databaseLine(p: Shown, locale: string | undefined): string | undefined {
  const ms = p.counts?.["answer_ms"];
  return ms === undefined || p.state === "unavailable" ? plainLine(p) : m.answersIn({ time: durationText(ms, locale) });
}

/** At the right of a row whose part is not well: a word or two. */
function endOf(p: Shown): string | undefined {
  if (rank(p.state) > 1) return undefined;
  if (p.reason === "low" || p.reason === "very_low") return m.nearlyFull();
  return p.reason === "full" ? m.full() : stateView(p.state).word;
}

const toneOf = (p: Shown): "err" | "warn" | undefined =>
  p.state === "failing" ? "err" : p.state === "ok" || idle(p) ? undefined : "warn";

/** One row for each part. The storage folder and the disk under it are one; the backups have rows of their own. */
export function healthRows(
  h: { parts: readonly Shown[]; checked_at: string },
  day: Day,
  locale: string | undefined,
): HealthRow[] {
  const row = (p: Shown, icon: IconName, line: string | undefined): HealthRow => {
    const [tone, end] = [toneOf(p), endOf(p)];
    return {
      id: p.part,
      icon,
      name: systemPart(p.part),
      ...(tone && { tone }),
      ...(line !== undefined && { line }),
      ...(end !== undefined && { end }),
    };
  };
  const by = (id: string) => h.parts.find((p) => p.part === id);
  const [database, disk, key] = [by("database"), by("disk"), by("signing_key")];
  const kept = [by("storage"), disk].filter((p) => p !== undefined);
  const worst = [...kept].sort((a, b) => Number(idle(a)) - Number(idle(b)) || rank(a.state) - rank(b.state))[0];
  const own = new Set(["database", "storage", "disk", "signing_key", "backup"]);
  return [
    ...(database ? [row(database, "db", databaseLine(database, locale))] : []),
    ...(worst
      ? [
          {
            ...row(worst, "layers", (disk && freeLine(disk, locale)) ?? plainLine(worst)),
            id: "storage",
            name: m.partStorage(),
          },
        ]
      : []),
    ...(key ? [row(key, "key", keyLine(key, h.checked_at, day, locale))] : []),
    ...h.parts.filter((p) => !own.has(p.part) && !idle(p)).map((p) => row(p, "pulse", plainLine(p))),
  ].map((r) => (r.tone ? { ...r, icon: r.tone } : r));
}

/** Says whether the install is ready, and the cause on standard error: run in the install folder on the machine itself. */
export const STATUS_COMMAND = "docker compose exec platformd platformd status --json --form compose";
