// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where somebody can be given a role, and where somebody is. Apart from model.ts, whose words few pages need.
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import { everyPage } from "#lib/tokens/sources.ts";

/** A workspace as a person's or a team's row names it, with the role held there. */
export type HeldRole = { id: string; name: string; role: string };
export type Place = { id: string; name: string };

const byName = (a: Place, b: Place) => a.name.localeCompare(b.name);

/** Every workspace, by name: an organization admin gives roles in all of them, also where they are not a member. */
export const placesQuery = () => ({
  queryKey: [...keys.workspaces(), "~every"] as const,
  queryFn: async (): Promise<Place[]> => {
    const all = await everyPage(async ({ page_token }) =>
      body(await api.GET("/api/v1/org/workspaces", { params: { query: { page_size: "1000", page_token } } })),
    );
    return all.map(({ id, name }) => ({ id, name })).sort(byName);
  },
});

/** The workspaces somebody is in, in their own right or through one of their teams, whatever the role, by name. What
 * lies in a workspace, its data and its requests, is served to its members only, an organization admin or not. */
export function placesOf(
  who: { workspaces: readonly HeldRole[]; teams: readonly { id: string }[] },
  teams: readonly { id: string; workspaces: readonly HeldRole[] }[],
): Place[] {
  const mine = new Set(who.teams.map((t) => t.id));
  const held = [...who.workspaces, ...teams.filter((t) => mine.has(t.id)).flatMap((t) => t.workspaces)];
  return [...new Map(held.map((w) => [w.id, { id: w.id, name: w.name }])).values()].sort(byName);
}

/** The workspaces of `places` that are among `others` too. */
export const inBoth = (places: readonly Place[], others: readonly Place[]): Place[] =>
  places.filter((p) => others.some((o) => o.id === p.id)).map(({ id, name }) => ({ id, name }));
