// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A person's state word and tone, and the organization's people list: the part of the people model the team
// and workspace pages share, and one person's account. Kept apart from `model.ts` so those pages do not load the People page's messages
// (U5 budget).

import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/principals.ts";
import { keys } from "#lib/query.ts";

export type Person = components["schemas"]["Person"];

/**
 * The organization stream's topics the people and teams pages watch: a person's change, a team's, and a team's
 * members (subject type `team_member`, as `workspace.member_add` has `workspace_member`). One list for the four
 * pages: each shows names or counts of the others.
 */
export const PEOPLE_TEAM_EVENTS = [
  "person.accept",
  "person.add",
  "person.deactivate",
  "person.reactivate",
  "person.update",
  "team.create",
  "team.delete",
  "team.member_add",
  "team.member_remove",
  "team.update",
] as const;

/**
 * The state as the page says it: `pending` is Invited, `deactivated` is Suspended (there is no separate
 * suspended state); a word the console does not know yet shows as the server wrote it.
 */
export function stateWord(state: string): string {
  switch (state) {
    case "pending":
      return m.statePending();
    case "active":
      return m.stateActive();
    case "deactivated":
      return m.stateDeactivated();
    default:
      return state;
  }
}

/** The badge tone of a state: Active ok, Invited info, Suspended warn, an unknown word plain. */
export function stateTone(state: string): "ok" | "info" | "warn" | "plain" {
  if (state === "active") return "ok";
  if (state === "pending") return "info";
  if (state === "deactivated") return "warn";
  return "plain";
}

/**
 * The last sign-in as the row says it: Never before the first, Today or Yesterday by the viewer's calendar,
 * otherwise the date.
 */
export function lastSignIn(p: Person, now: Date, date: Intl.DateTimeFormat): string {
  if (p.last_sign_in_at === undefined) return m.signInNever();
  const at = new Date(p.last_sign_in_at);
  // The calendar day in the formatter's time zone (the viewer's setting), not the browser's.
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: date.resolvedOptions().timeZone,
    year: "numeric",
    month: "numeric",
    day: "numeric",
  });
  const day = (d: Date) => {
    const n = (t: string) => Number(parts.formatToParts(d).find((x) => x.type === t)?.value);
    return Date.UTC(n("year"), n("month") - 1, n("day"));
  };
  const days = Math.round((day(now) - day(at)) / 86_400_000);
  if (days === 0) return m.signInToday();
  if (days === 1) return m.signInYesterday();
  return date.format(at);
}

/** One person, with the `version` a rename is based on. */
export const personQuery = (id: string) => ({
  queryKey: keys.person(id),
  queryFn: async () => body(await api.GET("/api/v1/org/people/{person}", { params: { path: { person: id } } })),
});

/** Every person of the organization, by name: the filters and their counts need the whole list. */
export const peopleQuery = () => ({
  queryKey: keys.people(),
  queryFn: async () => {
    const items: Person[] = [];
    let page_token: string | undefined;
    do {
      const page = body(await api.GET("/api/v1/org/people", { params: { query: { page_size: 1000, page_token } } }));
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** The roles Add people offers in the chosen workspace; `member` binds no role. */
export const ADD_ROLES = ["member", "viewer", "operator", "admin"] as const;
export type AddRole = (typeof ADD_ROLES)[number];
/** Viewer: a new person reads before they change anything. */
export const ADD_ROLE_DEFAULT: AddRole = "viewer";

export function addRoleWord(role: AddRole): string {
  if (role === "viewer") return m.roleViewer();
  if (role === "operator") return m.roleOperator();
  if (role === "admin") return m.roleAdmin();
  return m.roleMember();
}

/** A role held in a workspace, in the words of the role picker; a role the console does not know yet as the server
 * wrote it. */
export function roleWord(role: string): string {
  return (ADD_ROLES as readonly string[]).includes(role) ? addRoleWord(role as AddRole) : role;
}
