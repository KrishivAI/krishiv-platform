// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The maintenance settings of a table or of a workspace as a form: each setting is a text, and the empty text means
// "not set here", so the level above decides. A save replaces all of a level's settings.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys } from "#lib/catalog/keys.ts";

export type Maintenance = components["schemas"]["Maintenance"];
type Update = components["schemas"]["MaintenanceUpdate"];

export const FLAGS = ["expiry", "orphans"] as const;
export const NUMBERS = ["keepDays", "keepLast", "olderThan"] as const;
export type FlagKey = (typeof FLAGS)[number];
export type NumberKey = (typeof NUMBERS)[number];
export type Key = FlagKey | NumberKey;
export type Texts = Record<Key, string>;

export const flagOf = (s: Maintenance, key: FlagKey) =>
  key === "expiry" ? s.snapshot_expiry.enabled : s.orphans.enabled;
export const numberOf = (s: Maintenance, key: NumberKey) =>
  key === "keepDays"
    ? s.snapshot_expiry.keep_days
    : key === "keepLast"
      ? s.snapshot_expiry.keep_last
      : s.orphans.older_than_days;

/** The settings of a table, or of the workspace when no table is named. */
export const maintenanceQuery = (ws: string, table?: string) => ({
  queryKey: catalogKeys.maintenance(ws, table),
  queryFn: async (): Promise<Maintenance> =>
    table === undefined
      ? body(await api.GET("/api/v1/w/{ws}/maintenance", { params: { path: { ws } } }))
      : body(await api.GET("/api/v1/w/{ws}/tables/{id}/maintenance", { params: { path: { ws, id: table } } })),
});

export async function saveMaintenance(
  ws: string,
  table: string | undefined,
  version: number,
  update: Update,
): Promise<Maintenance> {
  const header = ifMatch(version);
  return table === undefined
    ? body(await api.PUT("/api/v1/w/{ws}/maintenance", { params: { path: { ws }, header }, body: update }))
    : body(
        await api.PUT("/api/v1/w/{ws}/tables/{id}/maintenance", {
          params: { path: { ws, id: table }, header },
          body: update,
        }),
      );
}

/** What this level sets itself, as text; empty where it inherits. */
export function ownTexts(s: Maintenance, level: "table" | "workspace"): Texts {
  const flag = (key: FlagKey) => {
    const f = flagOf(s, key);
    return f.source !== level ? "" : f.value ? "on" : "off";
  };
  const number = (key: NumberKey) => {
    const n = numberOf(s, key);
    return n.source === level ? String(n.value) : "";
  };
  return {
    expiry: flag("expiry"),
    keepDays: number("keepDays"),
    keepLast: number("keepLast"),
    orphans: flag("orphans"),
    olderThan: number("olderThan"),
  };
}

/** A typed number: `null` when empty, `undefined` when it is not a whole number within the setting's bounds. */
export function parseNumber(s: Maintenance, key: NumberKey, text: string): number | null | undefined {
  const typed = text.trim();
  if (typed === "") return null;
  if (!/^\d+$/.test(typed)) return undefined;
  const { floor, ceiling } = numberOf(s, key);
  const value = Number(typed);
  return value >= floor && value <= ceiling ? value : undefined;
}

const flagValue = (text: string) => (text === "" ? null : text === "on");

/** The body of a save. The numbers have passed `parseNumber`. */
export const updateOf = (s: Maintenance, t: Texts): Update => ({
  snapshot_expiry: {
    enabled: flagValue(t.expiry),
    keep_days: parseNumber(s, "keepDays", t.keepDays) ?? null,
    keep_last: parseNumber(s, "keepLast", t.keepLast) ?? null,
  },
  orphans: {
    enabled: flagValue(t.orphans),
    older_than_days: parseNumber(s, "olderThan", t.olderThan) ?? null,
  },
});

/** Whether a save starts deleting orphan files where none were deleted before. */
export const turnsOrphansOn = (s: Maintenance, t: Texts): boolean =>
  !s.orphans.enabled.value && (flagValue(t.orphans) ?? s.orphans.enabled.inherited);
