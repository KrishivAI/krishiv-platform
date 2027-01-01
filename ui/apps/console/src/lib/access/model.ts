// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Workspace access: the member rows (membership joined with the roles bound here) and who may be added. Objects,
// grants and explanations are in `objects.ts`: the Members list does not load them.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/access.ts";
import { keys } from "#lib/query.ts";
import type { Member, RoleBinding } from "./members.ts";

export { kindWord, membersQuery, rolesQuery, type Member, type RoleBinding } from "./members.ts";

export type Grant = components["schemas"]["Grant"];
export type ObjectGrants = components["schemas"]["ObjectGrants"];
export type ChainLink = components["schemas"]["ChainLink"];

export const VERBS = ["USE", "READ", "WRITE", "RUN", "CREATE", "MANAGE"] as const;

/** The workspace roles a member may be given here, weakest first. */
export const ROLES = ["viewer", "operator", "admin"] as const;

/**
 * One row of Members: a membership, or a role held here without one (an organization admin). `role` is the strongest
 * role, "" for none; an organization admin's is read-only here (it is given in the organization, not here).
 */
export type Row = {
  id: string;
  name: string;
  kind: string;
  email?: string | undefined;
  role: string;
  /** Roles held besides `role`: a change of the role replaces them all. */
  also: string[];
  member: boolean;
  /** The groups that make it a member, when it has no membership of its own: its role is then theirs. */
  through: string[];
  orgAdmin: boolean;
};

/** The strongest of the roles held: the last of `ROLES` that is there, else a word the console does not know yet. */
export function strongest(roles: readonly string[]): string {
  for (const r of [...ROLES].reverse()) if (roles.includes(r)) return r;
  return roles.find((r) => r !== "org_admin") ?? "";
}

/** The members, by name, then the principals that hold a role here without being members. */
export function rows(members: readonly Member[], bindings: readonly RoleBinding[]): Row[] {
  const bound = new Map(bindings.map((b) => [b.id, b]));
  const seen = new Set(members.map((mb) => mb.id));
  const row = (p: Member | RoleBinding, member: boolean): Row => {
    const own: readonly string[] = bound.get(p.id)?.roles ?? [];
    // A role of its own counts only with a membership of its own; each group's role goes to its members.
    const groups = "through" in p ? (p.through ?? []) : [];
    const roles = groups.length > 0 ? groups.flatMap((g) => bound.get(g.id)?.roles ?? []) : own;
    return {
      id: p.id,
      name: p.name,
      kind: p.principal.kind,
      email: "email" in p ? p.email : undefined,
      role: strongest(roles),
      also: groups.length > 0 ? [] : roles.filter((r) => r !== strongest(roles) && r !== "org_admin"),
      member,
      through: groups.map((g) => g.name ?? g.id),
      orgAdmin: own.includes("org_admin"),
    };
  };
  const byName = (a: Row, b: Row) => a.name.localeCompare(b.name);
  return [
    ...members.map((mb) => row(mb, true)).sort(byName),
    ...bindings
      .filter((b) => !seen.has(b.id) && b.roles.length > 0)
      .map((b) => row(b, false))
      .sort(byName),
  ];
}

/** The lists of members: groups are the teams, people everyone else (service principals and agents too). */
export type Who = "people" | "groups";

/**
 * The rows of one list from the pages read so far. Who holds a role here without a membership comes last, and only
 * once every page is read (`complete`): before that a member of a later page would be shown as not being one. The
 * server searches the members; those rows come from the roles, so the same search (a prefix) is done on them here.
 */
export function listRows(
  who: Who,
  members: readonly Member[],
  bindings: readonly RoleBinding[],
  complete: boolean,
  search: string,
): Row[] {
  const q = search.trim().toLocaleLowerCase();
  const wanted = (r: Row) => (r.kind === "team") === (who === "groups");
  return rows(members, bindings).filter(
    (r) => wanted(r) && (r.member || (complete && r.name.toLocaleLowerCase().startsWith(q))),
  );
}

/** The most the principal picker answers; it has no further pages. */
export const PICKER_LIMIT = 20;

/** Those of `all` without a membership of their own, in the server's order (exact names first): who is in only
 * through a group may still be added. */
export function addable<T extends { id: string }>(all: readonly T[], members: readonly Member[]): T[] {
  const there = new Set(members.filter((mb) => !mb.through?.length).map((mb) => mb.id));
  return all.filter((p) => !there.has(p.id));
}

/** A role as the page says it; "" is a member without one, an unknown word as the server wrote it. */
export function roleWord(role: string): string {
  if (role === "") return m.roleNone();
  if (role === "viewer") return m.roleViewer();
  if (role === "operator") return m.roleOperator();
  if (role === "admin") return m.roleAdmin();
  if (role === "org_admin") return m.roleOrgAdmin();
  return role;
}

/** One list's members, a page at a time, found by the start of a name or an address. Under the members' key, so a
 * change of a membership reads it again. */
export const memberPagesQuery = (ws: string, who: Who, search: string) => ({
  queryKey: [...keys.accessMembers(ws), who, search.trim()] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/members", {
        params: {
          path: { ws },
          query: {
            page_size: 100,
            page_token: pageParam,
            ...(search.trim() ? { q: search.trim() } : {}),
            ...(who === "groups" ? { kind: "team" as const } : { include: "team_members" as const }),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});
