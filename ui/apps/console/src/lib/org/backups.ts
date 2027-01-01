// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The install's backups, for the Admin area: the two reads, and what the page says of a schedule and of a backup. The
// server's lists of states, triggers and reasons are open, so a name this console does not know is shown as it is.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/backups.ts";
import { keys } from "#lib/query.ts";

export type Backup = components["schemas"]["Backup"];
export type BackupSchedule = components["schemas"]["BackupSchedule"];
export type BackupTarget = components["schemas"]["BackupTarget"];

/** How often the list is read while a backup waits or runs. */
const OPEN_POLL_MS = 5_000;

/** The key's second part is the subject of `backup_schedule.update`, so a change of the schedule refreshes the read. */
export const scheduleQuery = () => ({
  queryKey: [...keys.org(), "backup_schedule", "one"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org/system/backup-schedule")),
});

const isOpen = (b: Backup) => b.state === "queued" || b.state === "running";

/** The backups, newest first; the key's second part is the subject of `backup.create`. */
export const backupsQuery = () => ({
  queryKey: [...keys.org(), "backup", "list"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(await api.GET("/api/v1/org/system/backups", { params: { query: { page_token: pageParam } } })),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token || undefined,
  refetchInterval: (q: { state: { data?: { pages: { items: Backup[] }[] } } }) =>
    q.state.data?.pages.some((p) => p.items.some(isOpen)) ? OPEN_POLL_MS : (false as const),
});

/** Own keys only: a state the server names `constructor` is not a function of this table. */
const known = (table: Record<string, () => string>, key: string) =>
  Object.hasOwn(table, key) ? table[key]?.() : undefined;

const STATES: Record<string, () => string> = {
  queued: m.stateQueued,
  running: m.stateRunning,
  complete: m.stateComplete,
  failed: m.stateFailed,
};
export const stateText = (state: string): string => known(STATES, state) ?? state;
export const stateTone = (state: string) =>
  state === "complete" ? "ok" : state === "failed" ? "err" : state === "running" ? "info" : "plain";

const TRIGGERS: Record<string, () => string> = {
  schedule: m.triggerSchedule,
  manual: m.triggerManual,
  upgrade: m.triggerUpgrade,
};
export const triggerText = (trigger: string): string => known(TRIGGERS, trigger) ?? trigger;

const REASONS: Record<string, () => string> = {
  target_unreachable: m.reasonTargetUnreachable,
  target_refused: m.reasonTargetRefused,
  dump_failed: m.reasonDumpFailed,
  disk_full: m.reasonDiskFull,
  interrupted: m.reasonInterrupted,
  timeout: m.reasonTimeout,
};
/** Why a backup failed. */
export const failureText = (b: Pick<Backup, "reason">): string | undefined =>
  b.reason ? (known(REASONS, b.reason) ?? m.reasonOther({ reason: b.reason })) : undefined;

/** How long a backup took; `undefined` while it is not done, and when the two clocks do not agree. */
export function tookMs(b: Pick<Backup, "started_at" | "finished_at">): number | undefined {
  if (!b.started_at || !b.finished_at) return undefined;
  const ms = Date.parse(b.finished_at) - Date.parse(b.started_at);
  return ms >= 0 ? ms : undefined;
}

/** A date and time in the person's zone. */
export function whenText(iso: string, locale: string | undefined, timeZone: string | undefined): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short", timeZone }).format(at);
}

/** `install` is the name the server gives the install's own object store; every other one is the host's. */
export const targetText = (name: string): string => (name === "install" ? m.targetInstall() : name);

export const MOST_KEPT = 90;
/** How many backups to keep, as typed; `undefined` when it is not a whole number the server takes. */
export function parseKeep(text: string): number | undefined {
  const t = text.trim();
  const n = /^\d+$/.test(t) ? Number(t) : NaN;
  return n >= 1 && n <= MOST_KEPT ? n : undefined;
}

/** How the backups stand, from the newest ones. */
export interface Standing {
  /** The newest complete one. */
  last?: Backup;
  /** The one asked for and not ended yet. */
  open?: Backup;
  /** The newest that ended, when it failed. */
  failed?: Backup;
  /** How many failed after `last`. */
  failures: number;
  /** When a restore was last tried with one of them. */
  tried?: string;
}
export function standingOf(backups: readonly Backup[]): Standing {
  const at = backups.findIndex((b) => b.state === "complete");
  const last = backups[at];
  const since = (last ? backups.slice(0, at) : backups).filter((b) => b.state === "failed");
  const open = backups.find(isOpen);
  const tried = backups
    .flatMap((b) => b.verified_at ?? [])
    .sort()
    .at(-1);
  return {
    failures: since.length,
    ...(last && { last }),
    ...(open && { open }),
    ...(since[0] && { failed: since[0] }),
    ...(tried !== undefined && { tried }),
  };
}

/** The schedule's fields as the form holds them. */
export interface ScheduleEdit {
  enabled: boolean;
  cron: string;
  timezone: string;
  keep: string;
  target: string;
}
export const editOf = (s: BackupSchedule): ScheduleEdit => ({
  enabled: s.enabled,
  cron: s.cron,
  timezone: s.timezone,
  keep: String(s.keep),
  target: s.target,
});
export const sameEdit = (a: ScheduleEdit, b: ScheduleEdit): boolean =>
  a.enabled === b.enabled &&
  a.cron.trim() === b.cron.trim() &&
  a.timezone === b.timezone &&
  a.keep.trim() === b.keep.trim() &&
  a.target === b.target;

/** A schedule in one line, for what someone else set. */
export function summaryText(s: BackupSchedule): string {
  const values = { cron: s.cron, zone: s.timezone, keep: String(s.keep), target: targetText(s.target) };
  return s.enabled ? m.summaryOn(values) : m.summaryOff(values);
}

export type ScheduleField = "cron" | "timezone" | "keep" | "target";
/** The field the server refused: its hint names it (“Change `keep`.”). `undefined` when the refusal is not about one. */
export function refusedField(error: ApiError): ScheduleField | undefined {
  if (error.errorClass === "backup_target_unknown") return "target";
  if (error.errorClass !== "invalid_schedule") return undefined;
  const named = /`(cron|timezone|keep)`/.exec(error.body?.hint ?? "")?.[1];
  return (named as ScheduleField | undefined) ?? "cron";
}

export const SET_UP_COMMAND = "bin/krishiv-host backup init KIT_FILE";
/** After a restore the install is held until one of these ends the hold. */
export const RELEASE_COMMAND = "bin/krishiv-host restore release";
export const UNDO_COMMAND = "bin/krishiv-host restore --undo";
/** The commands that restore a backup. A dry run restores into a database of its own and changes nothing. */
export function restoreCommands(id: string | undefined): { attempt: string; run: string } {
  const run = `bin/krishiv-host restore ${id ?? "BACKUP_ID"} --kit KIT_FILE`;
  return { attempt: `${run} --dry-run`, run };
}
