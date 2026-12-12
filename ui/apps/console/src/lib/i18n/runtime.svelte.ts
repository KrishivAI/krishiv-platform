// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The message catalog's runtime: messages are typed functions generated per area from
// `messages/<locale>/<area>.json` (scripts/gen-messages.js), so a route carries only its own area's text. The
// base locale's text is compiled into the functions; other locales load on demand. Plurals use Intl.PluralRules.

export const BASE_LOCALE = "en";
export const LOCALES = ["en", "en-XA"] as const;
export type Locale = (typeof LOCALES)[number];

type Forms = Partial<Record<Intl.LDMLPluralRule, string>> & { other: string };
type Table = Record<string, string | Forms>;
type Loader = () => Promise<{ default: Table }>;

const state = $state<{ locale: Locale; loaded: number }>({ locale: BASE_LOCALE, loaded: 0 });
// eslint-disable-next-line svelte/prefer-svelte-reactivity -- not reactive state: `state.loaded` is the signal
const loaders = new Map<string, Partial<Record<Locale, Loader>>>();
// eslint-disable-next-line svelte/prefer-svelte-reactivity -- not reactive state: `state.loaded` is the signal
const tables = new Map<string, Table>(); // `${locale}/${area}`

/** The locale being switched to while `setLocale` loads its tables; areas that register meanwhile load for it. */
let pending: Locale | undefined;

async function loadArea(area: string, target: Locale): Promise<void> {
  const load = loaders.get(area)?.[target];
  if (!load || tables.has(`${target}/${area}`)) return;
  tables.set(`${target}/${area}`, (await load()).default);
  state.loaded++;
}

/** Called by each generated area module with its non-base locale loaders. */
export function register(area: string, byLocale: Partial<Record<Locale, Loader>>): void {
  loaders.set(area, byLocale);
  // An area imported after (or during) a switch, such as a lazily loaded route, loads its table now and
  // re-renders when it lands.
  // A table that fails to load leaves the base text in place (no unhandled rejection); a later switch tries again.
  const target = pending ?? state.locale;
  if (target !== BASE_LOCALE) loadArea(area, target).catch(() => {});
}

export function locale(): Locale {
  return state.locale;
}

// The person's time zone (`Me.time_zone`): every date the console shows is in it; undefined follows the
// browser's.
const zone = $state<{ name: string | undefined }>({ name: undefined });

/** The time zone dates are shown in, for `Intl.DateTimeFormat`'s `timeZone` (undefined: the browser's). */
export function timeZone(): string | undefined {
  return zone.name;
}

/** Sets the time zone dates are shown in; a name this browser does not know falls back to the browser's. */
export function setTimeZone(name: string | undefined | null): void {
  zone.name = name && knownZone(name) ? name : undefined;
}

function knownZone(name: string): boolean {
  try {
    new Intl.DateTimeFormat(undefined, { timeZone: name });
    return true;
  } catch {
    return false;
  }
}

/** The best supported locale for a list of preferences (navigator.languages, or the person's setting). */
export function pickLocale(preferred: readonly string[]): Locale {
  for (const p of preferred) {
    const exact = LOCALES.find((l) => l.toLowerCase() === p.toLowerCase());
    if (exact) return exact;
  }
  for (const p of preferred) {
    const lang = p.split("-")[0]?.toLowerCase();
    const near = LOCALES.find((l) => l.toLowerCase() === lang);
    if (near) return near;
  }
  return BASE_LOCALE;
}

/**
 * Loads every registered area's table for `next`, then switches; text re-renders through the $state. The last call
 * wins: a switch whose tables arrive after a newer `setLocale` call does not switch.
 */
export async function setLocale(next: Locale): Promise<void> {
  pending = next;
  try {
    if (next !== BASE_LOCALE) {
      // Loop until no area is missing: an area may register while the first round is awaited.
      for (;;) {
        const missing = [...loaders.keys()].filter((a) => loaders.get(a)?.[next] && !tables.has(`${next}/${a}`));
        if (missing.length === 0) break;
        await Promise.all(missing.map((a) => loadArea(a, next)));
        if (pending !== next) return;
      }
    }
    state.locale = next;
    if (typeof document !== "undefined") document.documentElement.lang = next;
  } finally {
    if (pending === next) pending = undefined;
  }
}

function lookup(area: string, key: string): string | Forms | undefined {
  void state.loaded; // a dependency, so text re-renders when a late table lands
  return state.locale === BASE_LOCALE ? undefined : tables.get(`${state.locale}/${area}`)?.[key];
}

function fill(template: string, values: Record<string, string | number> | undefined): string {
  if (!values) return template;
  return template.replace(/\{(\w+)\}/g, (whole, name: string) => {
    const v = values[name];
    if (v === undefined) return whole;
    return typeof v === "number" ? new Intl.NumberFormat(state.locale).format(v) : v;
  });
}

/** A message without plural forms. */
export function msg(area: string, key: string, base: string, values?: Record<string, string | number>): string {
  const t = lookup(area, key);
  return fill(typeof t === "string" ? t : base, values);
}

/** A message with plural forms, chosen by `values.count` and the locale's plural rules. */
export function plural(
  area: string,
  key: string,
  base: Forms,
  values: { count: number } & Record<string, string | number>,
): string {
  const t = lookup(area, key);
  const forms = typeof t === "object" ? t : base;
  const category = new Intl.PluralRules(state.locale).select(values.count);
  return fill(forms[category] ?? forms.other, values);
}
