// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where each holder's tokens are read and changed: the person's own and a service principal's.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { keys } from "#lib/query.ts";

export type Token = components["schemas"]["Token"];
export type NewToken = components["schemas"]["NewToken"];
export type CreatedToken = components["schemas"]["CreatedToken"];
export type TokenScope = components["schemas"]["TokenScope"];

/** An expiry closer than this shows in the warning tone (wireframe: "expiring soon in orange"). */
export const SOON_DAYS = 7;

/** One holder's tokens: the read and the two changes. */
export type TokenSource = {
  query: { queryKey: readonly string[]; queryFn: () => Promise<Token[]> };
  create: (token: NewToken) => Promise<CreatedToken>;
  revoke: (id: string) => Promise<void>;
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
