// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's sign-in settings: the four settings the page edits, each as the text of its field, their
// checks, and the identity providers' reads.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/signin.ts";
import { keys } from "#lib/query.ts";
import { LIFETIME_CEILING } from "#lib/tokens/limits.ts";

export type Setting = components["schemas"]["Setting"];
export type Provider = components["schemas"]["OidcProvider"];
export type ProviderCheck = components["schemas"]["ProviderCheck"];

/** The fields, with the key of the setting each one is. */
export const SETTING_KEYS = {
  methods: "sign_in.methods",
  steps: "sign_in.second_steps",
  idle: "session.idle_minutes",
  token: "token.max_days",
} as const;
export type SettingField = keyof typeof SETTING_KEYS;
export const SETTING_FIELDS = Object.keys(SETTING_KEYS) as SettingField[];

/** How people sign in, in the order offered. */
export const METHODS = ["password_and_second_step", "passkey_only", "oidc_only"] as const;

/** The second steps a password sign-in may take, in the order offered. */
export const SECOND_STEPS = ["passkey", "totp", "recovery"] as const;

/** The second steps a field's text holds. */
export const stepsOf = (text: string): string[] => (text === "" ? [] : text.split(","));

/** Second steps as a field's text: in the order offered, one the console does not know kept at the end. */
export function stepsText(steps: readonly string[]): string {
  const known: readonly string[] = SECOND_STEPS;
  return [...known.filter((s) => steps.includes(s)), ...steps.filter((s) => !known.includes(s))].join(",");
}

/** The ranges: LR30's 15 minutes to 30 days idle; identity section 6a's 1 to 365 days of a token. */
export const RANGES = { idle: [15, 43_200], token: [1, LIFETIME_CEILING] } as const;

/** The idle times offered, in minutes: 1, 8 and 12 hours, 1 and 7 days. A session ends after 7 days whatever is set. */
export const IDLE_CHOICES = [60, 480, 720, 1440, 10_080] as const;

/** The idle times to choose from, in order: those offered and the one set, which an API call may have put between. */
export function idleChoices(set: string): number[] {
  const parsed = parse("idle", set);
  const all = new Set<number>(IDLE_CHOICES);
  if (parsed.ok) all.add(Number(parsed.value));
  return [...all].sort((a, b) => a - b);
}

/** A number of minutes in the largest unit that says it whole. */
export function idleWord(minutes: number): string {
  if (minutes % 1440 === 0) return m.days({ count: minutes / 1440 });
  if (minutes % 60 === 0) return m.hours({ count: minutes / 60 });
  return m.minutes({ count: minutes });
}

/** A setting's value as its field shows it. */
export function textOf(value: unknown): string {
  if (Array.isArray(value)) return stepsText(value.filter((v) => typeof v === "string"));
  return typeof value === "string" || typeof value === "number" ? String(value) : "";
}

export type Parsed = { ok: true; value: string | number | string[] } | { ok: false; problem: string };

/** The value a field's text stands for, or what is wrong with it. */
export function parse(field: SettingField, text: string): Parsed {
  if (field === "methods") return { ok: true, value: text };
  if (field === "steps") {
    const steps = stepsOf(text);
    // Recovery codes only stand in for a passkey or an app that is lost.
    const enough = steps.includes("passkey") || steps.includes("totp");
    return enough ? { ok: true, value: steps } : { ok: false, problem: m.stepsNone() };
  }
  const t = text.trim();
  const [least, most] = RANGES[field];
  const n = /^\d+$/.test(t) ? Number(t) : NaN;
  return n >= least && n <= most ? { ok: true, value: n } : { ok: false, problem: m.numberInvalid({ least, most }) };
}

/** A way to sign in as the page says it; one the console does not know yet as the server wrote it. */
export function methodWord(method: string): string {
  if (method === "password_and_second_step") return m.methodPassword();
  if (method === "passkey_only") return m.methodPasskey();
  if (method === "oidc_only") return m.methodSso();
  return method;
}

/** A second step as the page says it; one the console does not know yet as the server wrote it. */
export function stepWord(step: string): string {
  if (step === "passkey") return m.stepPasskey();
  if (step === "totp") return m.stepApp();
  if (step === "recovery") return m.stepRecovery();
  return step;
}

/** Whether a text is an `https` address, which an issuer must be. */
export function isHttps(text: string): boolean {
  return URL.canParse(text) && new URL(text).protocol === "https:";
}

/** Whether the server refused because an organization admin would have no way in. */
export function losesAdmins(error: unknown): boolean {
  const lose = /^(krishiv_)?admins_would_lose_access$/i;
  return error instanceof ApiError && error.status === 409 && (lose.test(error.errorClass) || lose.test(error.code));
}

export const settingsQuery = () => ({
  queryKey: keys.orgSettings(),
  queryFn: async () => {
    const read = await Promise.all(
      SETTING_FIELDS.map(async (f) =>
        body(await api.GET("/api/v1/org/settings/{key}", { params: { path: { key: SETTING_KEYS[f] } } })),
      ),
    );
    return Object.fromEntries(SETTING_FIELDS.map((f, i) => [f, read[i]])) as Record<SettingField, Setting>;
  },
});

/** What the server's `:test` can say of a check, each with what to do about it. */
const OUTCOMES: ReadonlyMap<string, () => string> = new Map(
  Object.entries({
    ok: m.checkOk,
    not_checked: m.outcomeNotChecked,
    bad_address: m.outcomeBadAddress,
    unresolved: m.outcomeUnresolved,
    address_refused: m.outcomeAddressRefused,
    unreachable: m.outcomeUnreachable,
    tls_failed: m.outcomeTlsFailed,
    http_failed: m.outcomeHttpFailed,
    timeout: m.outcomeTimeout,
    too_large: m.outcomeTooLarge,
    error_status: m.outcomeErrorStatus,
    not_json: m.outcomeNotJson,
    issuer_mismatch: m.outcomeIssuerMismatch,
    incomplete: m.outcomeIncomplete,
    refused: m.outcomeRefused,
    not_a_key_set: m.outcomeNotAKeySet,
    no_usable_key: m.outcomeNoUsableKey,
  }),
);

/** Outcomes whose advice is about the issuer. The key set's address comes from the provider's configuration instead. */
const OF_THE_ADDRESS: ReadonlySet<string> = new Set(["bad_address", "unresolved", "too_large", "error_status"]);

/** A check's outcome in words; one the console does not know is shown as the server wrote it. */
export function outcomeWord({ check, outcome }: Pick<ProviderCheck, "check" | "outcome">): string {
  if (check === "key_set" && OF_THE_ADDRESS.has(outcome)) return m.outcomeKeysAddress();
  return OUTCOMES.get(outcome)?.() ?? m.outcomeOther({ word: outcome });
}

/** Every identity provider of the organization, by name. */
export const providersQuery = () => ({
  queryKey: keys.providers(),
  queryFn: async () => {
    const items: Provider[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/oidc-providers", { params: { query: { page_size: 1000, page_token } } }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items.sort((a, b) => a.name.localeCompare(b.name));
  },
});
