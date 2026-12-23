// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's product analytics: the two settings of the section, each as the text of its field, and their read.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/orgsettings.ts";
import { keys } from "#lib/query.ts";

type Setting = components["schemas"]["Setting"];

/** The fields, with the key of the setting each one is. */
export const ANALYTICS_KEYS = { events: "analytics.events", days: "analytics.retention_days" } as const;
export type AnalyticsField = keyof typeof ANALYTICS_KEYS;
export const ANALYTICS_FIELDS = Object.keys(ANALYTICS_KEYS) as AnalyticsField[];
export type AnalyticsSettings = Record<AnalyticsField, Setting>;

/** How long events may be kept, in days. */
export const DAYS = { least: 7, most: 395 } as const;

export type Parsed = { ok: true; value: string | number } | { ok: false; problem: string };

/** The value a field's text stands for, or what is wrong with it. */
export function parseAnalytics(field: AnalyticsField, text: string): Parsed {
  if (field === "events") return { ok: true, value: text };
  const t = text.trim();
  const n = /^\d+$/.test(t) ? Number(t) : NaN;
  return n >= DAYS.least && n <= DAYS.most
    ? { ok: true, value: n }
    : { ok: false, problem: m.analyticsDaysInvalid(DAYS) };
}

/** Whether a field's text stands for the value served: `030` is 30. */
export function sameAnalytics(field: AnalyticsField, text: string, served: unknown): boolean {
  const parsed = parseAnalytics(field, text);
  return parsed.ok && parsed.value === served;
}

/** A field's value in the page's words. */
export function analyticsWord(field: AnalyticsField, text: string): string {
  if (field === "events" && text === "on") return m.analyticsOn();
  if (field === "events" && text === "off") return m.analyticsOff();
  return text;
}

/** Both settings. */
export const analyticsQuery = () => ({
  queryKey: keys.analyticsSettings(),
  queryFn: async (): Promise<AnalyticsSettings> => {
    const read = (f: AnalyticsField) =>
      api.GET("/api/v1/org/settings/{key}", { params: { path: { key: ANALYTICS_KEYS[f] } } }).then(body);
    const [events, days] = await Promise.all([read("events"), read("days")]);
    return { events, days };
  },
});
