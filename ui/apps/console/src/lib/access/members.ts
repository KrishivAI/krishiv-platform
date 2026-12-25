// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who is in a workspace and with which roles, for pages that only name them: Access's own words are not loaded here.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/kinds.ts";
import { keys } from "#lib/query.ts";

export type Member = components["schemas"]["Member"];
export type RoleBinding = components["schemas"]["RoleBinding"];

/** A principal's name where the answer carries one, else its id. */
export const nameOf = (p: { id: string; name?: string | undefined }): string => p.name ?? p.id;

/** A principal's kind as the page says it; one the console does not know yet as the server wrote it. */
export function kindWord(kind: string): string {
  if (kind === "person") return m.kindPerson();
  if (kind === "team") return m.kindTeam();
  if (kind === "service_principal") return m.kindServicePrincipal();
  if (kind === "agent") return m.kindAgent();
  return kind;
}

/** Every member of the workspace: the pickers need the whole list. */
export const membersQuery = (ws: string) => ({
  queryKey: keys.accessMembers(ws),
  queryFn: async () => {
    const items: Member[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/members", {
          params: { path: { ws }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** Every role bound in the workspace. */
export const rolesQuery = (ws: string) => ({
  queryKey: keys.accessRoles(ws),
  queryFn: async () => {
    const items: RoleBinding[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/role-bindings", {
          params: { path: { ws }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});
