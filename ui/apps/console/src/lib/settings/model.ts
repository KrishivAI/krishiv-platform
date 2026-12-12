// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Workspace settings: the four keys the page edits, each as the text of its field, and the fields' checks. Sizes are
// typed in GB of 10^9 bytes, as tenancy counts them.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/settings.ts";
import { keys } from "#lib/query.ts";

export type Setting = components["schemas"]["Setting"];

/** The fields that are one setting each, with the key of the setting. */
export const SETTING_KEYS = {
  compute: "compute.default",
  read: "statement.read_threshold_bytes",
  quota: "schema.personal_quota_bytes",
  rows: "results.download_max_rows",
} as const;
export type SettingField = keyof typeof SETTING_KEYS;
export type Field = SettingField | "name";
export const SETTING_FIELDS = Object.keys(SETTING_KEYS) as SettingField[];

const GB = 1e9;

/** A setting's value as its field shows it: an id, a number of GB, a count; empty for `null`. */
export function textOf(field: SettingField, value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value !== "number") return "";
  return field === "read" || field === "quota" ? plain(value / GB) : String(value);
}

/** A number without an exponent: 1e-9 is `0.000000001`, which the field takes back. */
function plain(n: number): string {
  return n.toFixed(9).replace(/\.?0+$/, "");
}

export type Parsed = { ok: true; value: string | number | null } | { ok: false; problem: string };

/** The value a field's text stands for, or what is wrong with it. */
export function parse(field: SettingField, text: string): Parsed {
  const t = text.trim();
  if (field === "compute") return { ok: true, value: t === "" ? null : t };
  if (field === "rows") {
    const n = /^(\d+|\d{1,3}(,\d{3})+)$/.test(t) ? Number(t.replaceAll(",", "")) : 0;
    return n >= 1 && Number.isSafeInteger(n) ? { ok: true, value: n } : { ok: false, problem: m.rowsInvalid() };
  }
  if (field === "quota" && t === "") return { ok: true, value: null };
  const bytes = /^\d+(\.\d{1,9})?$/.test(t) ? Math.round(Number(t) * GB) : NaN;
  return Number.isSafeInteger(bytes) ? { ok: true, value: bytes } : { ok: false, problem: m.sizeInvalid() };
}

export const settingsQuery = (ws: string) => ({
  queryKey: keys.settings(ws),
  queryFn: async () => {
    const read = await Promise.all(
      SETTING_FIELDS.map(async (f) =>
        body(await api.GET("/api/v1/w/{ws}/settings/{key}", { params: { path: { ws, key: SETTING_KEYS[f] } } })),
      ),
    );
    return Object.fromEntries(SETTING_FIELDS.map((f, i) => [f, read[i]])) as Record<SettingField, Setting>;
  },
});

export const workspaceQuery = (ws: string) => ({
  queryKey: keys.workspaceOne(ws),
  queryFn: async () => body(await api.GET("/api/v1/org/workspaces/{ws}", { params: { path: { ws } } })),
});
