// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Tokens, the person's own and a service principal's: the lifetimes the form offers, the body it sends, how the list
// shows a token's workspaces and its expiry, and where each holder's tokens are read and changed.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/tokens.ts";
import { keys } from "#lib/query.ts";
import { api, body } from "#lib/api/client.ts";
import { LIFETIME_CEILING } from "#lib/tokens/limits.ts";

export type Token = components["schemas"]["Token"];
export type NewToken = components["schemas"]["NewToken"];
export type CreatedToken = components["schemas"]["CreatedToken"];
export type TokenScope = components["schemas"]["TokenScope"];

/** The scopes, narrowest first; `read` is the default. */
export const SCOPES: readonly TokenScope[] = ["read", "run", "write"];

const DAY = 86_400_000;

/** The lifetimes offered, in days; `null` is the organization's longest, which the server applies. */
export const LIFETIMES: readonly (number | null)[] = [7, 30, 90, 180, LIFETIME_CEILING, null];
/** 90 days (LR30). */
export const LIFETIME_DEFAULT = 90;

/** The lifetimes offered under the organization's maximum (`max_token_lifetime_days`): only those shorter than it,
 * then the maximum itself as `null`. A fixed choice equal to the maximum would send `client now + max days`, which the
 * server refuses when the browser's clock runs ahead of it; `null` lets the server apply the maximum. */
export function lifetimeChoices(max: number): (number | null)[] {
  return LIFETIMES.filter((d) => d === null || d < max);
}

/** 90 days, or the organization's longest (`null`) when that is 90 days or less. */
export function defaultLifetime(max: number): number | null {
  return LIFETIME_DEFAULT < max ? LIFETIME_DEFAULT : null;
}

export function scopeWord(scope: TokenScope): string {
  if (scope === "run") return m.scopeRun();
  if (scope === "write") return m.scopeWrite();
  return m.scopeRead();
}
/** An expiry closer than this shows in the warning tone (wireframe: "expiring soon in orange"). */
export const SOON_DAYS = 7;

/** The body of `POST /api/v1/me/tokens`: the name trimmed, the scope, no `workspaces` for every workspace, an end
 * `days` ahead (none for the organization's longest). */
export function newTokenBody(
  name: string,
  scope: TokenScope,
  workspace: string,
  days: number | null,
  now: number,
): NewToken {
  const out: NewToken = { name: name.trim(), scope };
  if (workspace !== "") out.workspaces = [workspace];
  if (days !== null) out.expires_at = new Date(now + days * DAY).toISOString();
  return out;
}

/** The "Can" cell: the scope, then the workspaces (wireframe: "Read, acme-prod"); the scope alone where workspaces are
 * not `named`. */
export function canText(
  t: Pick<Token, "scope" | "workspaces">,
  names: ReadonlyMap<string, string>,
  named = true,
): string {
  if (!named) return scopeWord(t.scope);
  return m.can({ scope: scopeWord(t.scope), workspaces: workspacesText(t.workspaces, names) });
}

/** The last-used cell: the time and, when known, the client (`Nov 28, 2026, 2:00 AM, Airflow 3.1`). */
export function lastUsedText(
  t: Pick<Token, "last_used_at" | "last_used_client">,
  dateTime: Intl.DateTimeFormat,
): string {
  if (!t.last_used_at) return m.never();
  const at = dateTime.format(Date.parse(t.last_used_at));
  return t.last_used_client ? m.lastUsedWith({ at, client: t.last_used_client }) : at;
}

/** The workspaces part: names where the list knows them, the id otherwise; empty is every workspace. */
export function workspacesText(ids: readonly string[], names: ReadonlyMap<string, string>): string {
  if (ids.length === 0) return m.every();
  return ids.map((id) => names.get(id) ?? id).join(", ");
}

export type Expiry = { text: string; tone: "plain" | "soon" | "gone" };

/** The expires cell: the date, or "in 3 days" (warning) within `SOON_DAYS`, "Expired" once past. */
export function expiry(expiresAt: string | undefined, now: number, date: Intl.DateTimeFormat): Expiry {
  if (!expiresAt) return { text: m.noExpiry(), tone: "plain" };
  const at = Date.parse(expiresAt);
  if (at <= now) return { text: m.expired(), tone: "gone" };
  const days = Math.floor((at - now) / DAY);
  if (days === 0) return { text: m.expiresToday(), tone: "soon" };
  if (days < SOON_DAYS) return { text: m.expiresIn({ count: days }), tone: "soon" };
  return { text: date.format(at), tone: "plain" };
}

/** One holder's tokens: the read and the two changes. */
export type TokenSource = {
  query: { queryKey: readonly string[]; queryFn: () => Promise<Token[]> };
  create: (token: NewToken) => Promise<CreatedToken>;
  revoke: (id: string) => Promise<void>;
};

/** The words that differ by holder. */
export type TokenTexts = {
  scopeHelp: string;
  allWorkspaces: string;
  emptyTitle: string;
  emptyBody: string;
  listLabel: string;
  /** Under the expiry choice, when an admin limits how long a token lasts. */
  maxLine: (args: { count: number }) => string;
};

/** Every page (1,000 each, the most a page holds): a holder's tokens are few, and a revoke must find any. */
export async function everyPage<T>(
  read: (query: { page_size: number; page_token?: string }) => Promise<{ items: T[]; next_page_token?: string }>,
): Promise<T[]> {
  const items: T[] = [];
  let page_token: string | undefined;
  do {
    const page = await read({ page_size: 1000, page_token });
    items.push(...page.items);
    page_token = page.next_page_token;
  } while (page_token);
  return items;
}

export const MY_TOKENS: TokenSource = {
  query: {
    queryKey: keys.myTokens(),
    queryFn: () => everyPage(async (query) => body(await api.GET("/api/v1/me/tokens", { params: { query } }))),
  },
  create: async (token) => body(await api.POST("/api/v1/me/tokens", { body: token })),
  revoke: async (token) => {
    await api.DELETE("/api/v1/me/tokens/{token}", { params: { path: { token } } });
  },
};

/** A service principal's tokens, for organization admins. */
export const serviceTokens = (service_principal: string): TokenSource => ({
  query: {
    queryKey: keys.serviceTokens(service_principal),
    queryFn: () =>
      everyPage(async (query) =>
        body(
          await api.GET("/api/v1/org/service-principals/{service_principal}/tokens", {
            params: { path: { service_principal }, query },
          }),
        ),
      ),
  },
  create: async (token) =>
    body(
      await api.POST("/api/v1/org/service-principals/{service_principal}/tokens", {
        params: { path: { service_principal } },
        body: token,
      }),
    ),
  revoke: async (token) => {
    await api.DELETE("/api/v1/org/service-principals/{service_principal}/tokens/{token}", {
      params: { path: { service_principal, token } },
    });
  },
});

/** The events `/me/tokens` watches: a token made or revoked in another tab or browser shows here, and
 * so do the CLI tokens a password change or "sign out everywhere" ends. */
export const TOKEN_EVENTS = ["token.create", "token.delete", "credential.update", "session.revoke_all"] as const;
