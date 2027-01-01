// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a service principal holds a role. Apart from model.ts, so that the page loads the access code only with the
// part that shows it.
import type { components } from "#lib/api/schema.gen.ts";
import { rolesQuery } from "#lib/access/members.ts";
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";

export type WorkspaceRoles = { workspace: components["schemas"]["Workspace"]; roles: string[] };

/** What `read` answers for every workspace, in the order the server lists them, a few at a time. */
async function inEvery<T>(read: (ws: string) => Promise<T>) {
  const workspaces: WorkspaceRoles["workspace"][] = [];
  let page_token: string | undefined;
  do {
    const page = body(await api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "100", page_token } } }));
    workspaces.push(...page.items);
    page_token = page.next_page_token;
  } while (page_token);
  const found: { workspace: WorkspaceRoles["workspace"]; read: T }[] = [];
  for (let i = 0; i < workspaces.length; i += 6)
    found.push(
      ...(await Promise.all(
        workspaces.slice(i, i + 6).map(async (workspace) => ({ workspace, read: await read(workspace.name) })),
      )),
    );
  return found;
}

/** Roles are kept per workspace, so each one's list is read. */
const everyRole = () => inEvery((ws) => rolesQuery(ws).queryFn());

/** Whether `id` is a member of `ws`, by itself or through a team. */
async function isMember(ws: string, id: string): Promise<boolean> {
  let page_token: string | undefined;
  do {
    const page = body(
      await api.GET("/api/v1/w/{ws}/members", {
        params: {
          path: { ws },
          query: { page_size: 1000, page_token, include: "team_members", kind: "service_principal" },
        },
      }),
    );
    if (page.items.some((x) => x.principal.id === id)) return true;
    page_token = page.next_page_token;
  } while (page_token);
  return false;
}

/** The workspaces it can use something in: a role of its own, or a member (a service account also through a team).
 * `member` says whether the workspace's Access knows it: an agent can hold a role without being a member. */
export const servicePrincipalPlacesQuery = (id: string) => ({
  queryKey: [...keys.servicePrincipalRoles(id), "places"],
  queryFn: async () => {
    const all = await inEvery(async (ws) => {
      const [bound, member] = await Promise.all([rolesQuery(ws).queryFn(), isMember(ws, id)]);
      return { role: (bound.find((r) => r.id === id)?.roles.length ?? 0) > 0, member };
    });
    return all
      .filter(({ read }) => read.role || read.member)
      .map(({ workspace, read }) => ({ workspace, member: read.member }));
  },
});

/** The workspaces where it holds a role. */
export const servicePrincipalRolesQuery = (id: string) => ({
  queryKey: keys.servicePrincipalRoles(id),
  queryFn: async (): Promise<WorkspaceRoles[]> =>
    (await everyRole())
      .map(({ workspace, read }) => ({ workspace, roles: read.find((r) => r.id === id)?.roles ?? [] }))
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
    for (const { workspace, read } of all)
      for (const { id, roles } of read) {
        const role = roleOf(roles);
        if (role) (held[id] ??= []).push({ workspace: workspace.name, role });
      }
    return { held, count: all.length };
  },
};
