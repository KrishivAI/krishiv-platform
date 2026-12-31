// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a service principal holds a role. Apart from model.ts, so that the page loads the access code only with the
// part that shows it.
import type { components } from "#lib/api/schema.gen.ts";
import { rolesQuery } from "#lib/access/members.ts";
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export type WorkspaceRoles = { workspace: components["schemas"]["Workspace"]; roles: string[] };

/** Every workspace with the roles bound in it, in the order the server lists them. Roles are kept per workspace, so
 * each one's list is read, a few at a time. */
async function everyRole() {
  const workspaces: WorkspaceRoles["workspace"][] = [];
  let page_token: string | undefined;
  do {
    const page = body(await api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "100", page_token } } }));
    workspaces.push(...page.items);
    page_token = page.next_page_token;
  } while (page_token);
  const found: { workspace: WorkspaceRoles["workspace"]; bound: { id: string; roles: string[] }[] }[] = [];
  for (let i = 0; i < workspaces.length; i += 6)
    found.push(
      ...(await Promise.all(
        workspaces
          .slice(i, i + 6)
          .map(async (workspace) => ({ workspace, bound: await rolesQuery(workspace.name).queryFn() })),
      )),
    );
  return found;
}

/** The workspaces where it holds a role. */
export const servicePrincipalRolesQuery = (id: string) => ({
  queryKey: keys.servicePrincipalRoles(id),
  queryFn: async (): Promise<WorkspaceRoles[]> =>
    (await everyRole())
      .map(({ workspace, bound }) => ({ workspace, roles: bound.find((r) => r.id === id)?.roles ?? [] }))
      .filter((w) => w.roles.length > 0),
});

/** Of the roles bound to one, the one that counts; "member" alone is no role. */
export const roleOf = (roles: readonly string[]) => ["admin", "operator", "viewer"].find((r) => roles.includes(r));

/** Every principal's roles by its id, for the list: `count` is the number of workspaces. */
export const everyRoleQuery = {
  queryKey: keys.servicePrincipalRoles("every"),
  queryFn: async () => {
    const all = await everyRole();
    const held: Record<string, { workspace: string; role: string }[]> = {};
    for (const { workspace, bound } of all)
      for (const { id, roles } of bound) {
        const role = roleOf(roles);
        if (role) (held[id] ??= []).push({ workspace: workspace.name, role });
      }
    return { held, count: all.length };
  },
};
