// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The organization's teams as one list, in a module of its own: the people page's Add form reads it without loading
// the teams pages' messages.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

type Team = components["schemas"]["Team"];

export const teamsQuery = () => ({
  queryKey: keys.teams(),
  queryFn: async () => {
    const items: Team[] = [];
    let page_token: string | undefined;
    do {
      const page = body(await api.GET("/api/v1/org/teams", { params: { query: { page_size: 1000, page_token } } }));
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});
