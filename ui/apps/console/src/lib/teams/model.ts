// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Teams of the organization (wireframes teams.html and team.html): the list's search, the workspace roles a
// team holds, a member's kind, who may still be added, and the reads.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/teams.ts";
import { roleWord } from "#lib/people/state.ts";
import type { Person } from "#lib/people/state.ts";
import { keys } from "#lib/query.ts";

export type Team = components["schemas"]["Team"];
export type Member = components["schemas"]["Member"];

/** The teams whose name holds the search text (any case, spaces at the ends ignored). */
export function filterTeams(teams: readonly Team[], search: string): Team[] {
  const q = search.trim().toLocaleLowerCase();
  return q === "" ? [...teams] : teams.filter((t) => t.name.toLocaleLowerCase().includes(q));
}

/** The team's workspaces, one `workspace: role` each (direct memberships, the strongest role bound to the team),
 * by workspace name; the role alone where workspaces are not `named`. The id is the workspace's: two can have the
 * same text. */
export function workspaceRoles(t: Team, named = true): { id: string; text: string }[] {
  return [...t.workspaces]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((w) => ({
      id: w.id,
      text: named ? m.workspaceRole({ workspace: w.name, role: roleWord(w.role) }) : roleWord(w.role),
    }));
}

/** A member's kind as the page says it; a kind the console does not know yet as the server wrote it. */
export function kindWord(kind: string): string {
  if (kind === "person") return m.kindPerson();
  if (kind === "service_principal") return m.kindServicePrincipal();
  if (kind === "team") return m.kindTeam();
  if (kind === "agent") return m.kindAgent();
  return kind;
}

/** Who may be added: the active and invited people not yet members, by name (a suspended person cannot sign in,
 * so adding them gives nothing until they are restored). */
export function addable(people: readonly Person[], members: readonly Member[]): Person[] {
  const inTeam = new Set(members.map((mb) => mb.id));
  return people
    .filter((p) => (p.state === "active" || p.state === "pending") && !inTeam.has(p.id))
    .sort((a, b) => a.name.localeCompare(b.name));
}

/** A team name: trimmed; the reason it cannot be sent, or `undefined`. */
export function nameProblem(name: string): string | undefined {
  if (name.trim() === "") return m.nameRequired();
  return undefined;
}

/** What the page says when the server refuses a name: a `409` is another team with that name (names are unique by
 * their folded form); `undefined` for any other error, which the page shows as the server wrote it. */
export function nameRefusal(error: unknown, name: string): string | undefined {
  if (error instanceof ApiError && error.status === 409) return m.nameTaken({ name });
  return undefined;
}

/** Every team of the organization, by name: the search needs the whole list. */
export { teamsQuery } from "./query.ts";

/** One team, with the `version` a rename or delete is based on. */
export const teamQuery = (id: string) => ({
  queryKey: keys.team(id),
  queryFn: async () => body(await api.GET("/api/v1/org/teams/{team}", { params: { path: { team: id } } })),
});

/** The team's members (the server's order: name, id), every page. */
export const membersQuery = (id: string) => ({
  queryKey: keys.teamMembers(id),
  queryFn: async () => {
    const items: Member[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/teams/{team}/members", {
          params: { path: { team: id }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});
