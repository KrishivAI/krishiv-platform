// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a service principal holds a role. Apart from model.ts, so that the page loads the access code only with the
// part that shows it.
import type { components } from "#lib/api/schema.gen.ts";
import { rolesQuery } from "#lib/access/model.ts";
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export type WorkspaceRoles = { workspace: components["schemas"]["Workspace"]; roles: string[] };

/** The workspaces where it holds a role, in the order the server lists them. Roles are kept per workspace, so each
 * one's list is read, a few at a time. */
export const servicePrincipalRolesQuery = (id: string) => ({
  queryKey: keys.servicePrincipalRoles(id),
  queryFn: async () => {
    const workspaces: WorkspaceRoles["workspace"][] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "100", page_token } } }),
      );
      workspaces.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    const found: WorkspaceRoles[] = [];
    for (let i = 0; i < workspaces.length; i += 6)
      found.push(
        ...(await Promise.all(
          workspaces.slice(i, i + 6).map(async (workspace) => ({
            workspace,
            roles: (await rolesQuery(workspace.name).queryFn()).find((r) => r.id === id)?.roles ?? [],
          })),
        )),
      );
    return found.filter((w) => w.roles.length > 0);
  },
});
