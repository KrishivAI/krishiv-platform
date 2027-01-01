// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's service principals: the list's search, what a name is refused for, the reads and the events
// the pages watch.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/serviceprincipals.ts";
import { keys } from "#lib/query.ts";

export type ServicePrincipal = components["schemas"]["ServicePrincipal"];

/** The audit actions of identity section 6; their subjects are `service_principal` and, for a service token, `token`. */
export const SERVICE_PRINCIPAL_EVENTS = [
  "service_principal.create",
  "service_principal.update",
  "service_principal.delete",
  "service_principal.deactivate",
  "service_principal.reactivate",
] as const;
export const SERVICE_TOKEN_EVENTS = ["token.create", "token.delete"] as const;
export const TRUST_RULE_EVENTS = ["trust_rule.create", "trust_rule.delete"] as const;

/** The ones whose name holds the search text (any case, spaces at the ends ignored). */
export function filterByName(all: readonly ServicePrincipal[], search: string): ServicePrincipal[] {
  const q = search.trim().toLocaleLowerCase();
  return q === "" ? [...all] : all.filter((s) => s.name.toLocaleLowerCase().includes(q));
}

/** The reason a name cannot be sent, or `undefined`. */
export function nameProblem(name: string): string | undefined {
  return name.trim() === "" ? m.nameRequired() : undefined;
}

/** What the page says when the server refuses a name with a `409`; `undefined` for any other error, which the page
 * shows as the server wrote it. */
export function nameRefusal(error: unknown, name: string): string | undefined {
  return error instanceof ApiError && error.status === 409 ? m.nameTaken({ name }) : undefined;
}

export const servicePrincipalsQuery = () => ({
  queryKey: keys.servicePrincipals(),
  // Every page: the search needs the whole list.
  queryFn: async () => {
    const items: ServicePrincipal[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/service-principals", { params: { query: { page_size: 1000, page_token } } }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** One service principal, with the `version` a rename or delete is based on. */
export const servicePrincipalQuery = (id: string) => ({
  queryKey: keys.servicePrincipal(id),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/org/service-principals/{service_principal}", {
        params: { path: { service_principal: id } },
      }),
    ),
});
