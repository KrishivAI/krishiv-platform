// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// People of the organization: the list's search, their roles and what an action on a person is refused with.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/people.ts";
import type { HeldRole } from "#lib/people/places.ts";
import { ADD_ROLES, roleWord, stateWord, type Person } from "#lib/people/state.ts";
import { keys } from "#lib/query.ts";

export {
  ADD_ROLES,
  ADD_ROLE_DEFAULT,
  addRoleWord,
  lastSignIn,
  peopleQuery,
  personQuery,
  roleWord,
  stateTone,
  stateWord,
  type AddRole,
  type Person,
} from "#lib/people/state.ts";
export type NewPerson = components["schemas"]["NewPerson"];
export type AddedPerson = components["schemas"]["AddedPerson"];
export type OneUseCode = components["schemas"]["OneUseCode"];
export type OwnedObject = components["schemas"]["OwnedObject"];

/** The people whose name, email or state holds the search text (any case, spaces at the ends ignored). */
export function filterPeople(people: readonly Person[], search: string): Person[] {
  const q = search.trim().toLocaleLowerCase();
  if (q === "") return [...people];
  return people.filter((p) =>
    [p.name, p.email, p.state === "active" ? "" : stateWord(p.state)].some((t) => t.toLocaleLowerCase().includes(q)),
  );
}

/** The strongest role somebody has in one workspace: their `own`, or one that only `teams` of theirs give them. */
export type Held = { id: string; name: string; role: string; teams: string[]; own: boolean };

/** Where somebody has a role, by the workspace's name: the strongest one there, whether their own or one of their
 * teams'. A role only teams give names those teams, since it is changed there. */
export function heldRoles(
  p: { workspaces: readonly HeldRole[]; teams: readonly { id: string }[] },
  teams: readonly { id: string; name: string; workspaces: readonly HeldRole[] }[] = [],
): Held[] {
  const mine = new Set(p.teams.map((t) => t.id));
  const held = [
    ...p.workspaces.map((w) => ({ ...w, team: undefined })),
    ...teams.filter((t) => mine.has(t.id)).flatMap((t) => t.workspaces.map((w) => ({ ...w, team: t.name }))),
  ];
  const rank = (role: string) => (ADD_ROLES as readonly string[]).indexOf(role);
  const byId = new Map<string, Held>();
  for (const w of held) {
    const best = byId.get(w.id);
    if (!best || rank(w.role) > rank(best.role))
      byId.set(w.id, {
        id: w.id,
        name: w.name,
        role: w.role,
        teams: w.team === undefined ? [] : [w.team],
        own: !w.team,
      });
    else if (w.role === best.role && w.team !== undefined) best.teams.push(w.team);
  }
  for (const w of byId.values()) w.teams.sort((a, b) => a.localeCompare(b));
  return [...byId.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/** `heldRoles` in words, one `workspace: role` each. The role alone where workspaces are not `named`; without
 * `nameTeams`, no team is named. The id is the workspace's: two can have the same text. */
export function workspaceRoles(
  p: Pick<Person, "workspaces" | "teams">,
  teams: Parameters<typeof heldRoles>[1] = [],
  named = true,
  nameTeams = true,
): { id: string; text: string }[] {
  return heldRoles(p, teams).map((w) => {
    const role = named ? m.workspaceRole({ workspace: w.name, role: roleWord(w.role) }) : roleWord(w.role);
    return {
      id: w.id,
      text: w.own || !nameTeams ? role : m.roleThrough({ role, teams: w.teams.join(", ") }),
    };
  });
}

/** Suspend's new owner, for its refusals: their name, a workspace's name by id (the id when unknown), and whether
 * workspaces are named at all. */
export type Reassign = { target?: string; wsName?: (id: string) => string | undefined; named?: boolean };

/**
 * The workspaces a `409 reassign_not_member` names. The key is not pinned in the API yet, so `workspaces` may
 * hold ids or `{id, name}` objects; anything else names none.
 */
export function notMemberOf(error: ApiError, wsName: (id: string) => string | undefined = () => undefined): string[] {
  const details = error.body?.details;
  if (details === undefined || Array.isArray(details)) return [];
  const list: unknown = (details as Record<string, unknown>)["workspaces"];
  if (!Array.isArray(list)) return [];
  return list.flatMap((w: unknown) => {
    if (typeof w === "string") return [wsName(w) ?? w];
    if (typeof w === "object" && w !== null) {
      const { id, name } = w as { id?: unknown; name?: unknown };
      if (typeof name === "string") return [name];
      if (typeof id === "string") return [wsName(id) ?? id];
    }
    return [];
  });
}

/**
 * What the page says when the server refuses a change to a person for a reason of its own: the invitation was
 * already accepted, an admin suspending themselves, the last admin, a new owner Suspend cannot hand things to;
 * `undefined` for any other error, which the page shows as the server wrote it. A reset of the caller's own
 * sign-in, or under `oidc_only`, is refused too.
 */
export function refusal(error: unknown, name: string, reassign: Reassign = {}): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  const target = reassign.target ?? m.theNewOwner();
  if (error.code === "reassign_not_member") {
    const where = notMemberOf(error, reassign.wsName);
    if (where.length === 0 || reassign.named === false) return m.reassignNotMemberAny({ target, name });
    return m.reassignNotMember({ target, name, workspaces: where.join(", ") });
  }
  if (error.code === "reassign_inactive") return m.reassignInactive({ target, name });
  if (error.code === "reassign_kind") return m.reassignKind({ name });
  if (error.code === "reassign_unknown") return m.reassignUnknown();
  if (error.code === "reassign_self") return m.reassignSelf({ name });
  if (error.code === "answer_shown_once") return m.answerShownOnce();
  if (error.code === "person_not_pending") return m.notPending({ name });
  if (error.code === "deactivate_self") return m.deactivateSelf();
  if (error.code === "last_admin") return m.lastAdmin({ name });
  if (error.code === "reset_self") return m.resetSelf();
  if (error.code === "reset_oidc_only") return m.resetOidcOnly({ name });
  if (error.code === "reset_no_password") return m.resetNoPassword({ name });
  return undefined;
}

/** A reset refused because the address typed for its email is not the person's. */
export function notTheirs(error: unknown): boolean {
  const details: unknown = error instanceof ApiError && error.status === 400 ? error.body?.details : undefined;
  return (
    Array.isArray(details) && details.some((d: unknown) => (d as { field?: unknown } | null)?.field === "email_to")
  );
}

/** Everything the person owns (the server's order: workspace, kind, id), every page: Suspend offers to move it all. */
export const ownedQuery = (id: string) => ({
  queryKey: keys.personOwned(id),
  queryFn: async () => {
    const items: OwnedObject[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/people/{person}/owned", {
          params: { path: { person: id }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** The kind of an owned object as the page says it; a kind the console does not know yet as the server wrote it. */
export function kindWord(kind: string): string {
  if (kind === "job") return m.kindJob();
  if (kind === "compute") return m.kindCompute();
  return kind;
}

/**
 * Who may take over what a suspended person owns: the other active people, by name. Unmanaged service principals
 * come with their own page.
 */
export function newOwners(people: readonly Person[], leaving: string): Person[] {
  return people.filter((p) => p.state === "active" && p.id !== leaving).sort((a, b) => a.name.localeCompare(b.name));
}

/** A rename's name: trimmed; the reason it cannot be sent, or `undefined`. */
export function nameProblem(name: string): string | undefined {
  if (name.trim() === "") return m.nameRequired();
  return undefined;
}
