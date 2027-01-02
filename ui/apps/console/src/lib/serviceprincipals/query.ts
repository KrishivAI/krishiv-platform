// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's service principals, all of them; apart from `model.ts`, for the audit log, which only needs their
// names.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export const servicePrincipalsQuery = () => ({
  queryKey: keys.servicePrincipals(),
  // Every page: the search needs the whole list.
  queryFn: async () => {
    const items: components["schemas"]["ServicePrincipal"][] = [];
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
