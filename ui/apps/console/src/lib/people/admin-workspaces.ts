// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspaces somebody may add members to. Apart from model.ts, whose words few pages need.

/** A workspace as a person's or a team's row names it, with the role held there. */
export type HeldRole = { id: string; name: string; role: string };

/** The workspaces Add people offers: those where the caller is admin, in their own right or through one of their
 * teams, by name. `/w/{ws}/members` and `/w/{ws}/role-bindings` ask for that workspace's admin (X1); being an
 * organization admin is not enough, so any other workspace would only fail for every person. Phase 1's workspace
 * roles are the fixed viewer, operator and admin (X7), so only `admin` passes X1. */
export function adminWorkspaces(
  me: { workspaces: readonly HeldRole[]; teams: readonly { id: string }[] },
  teams: readonly { id: string; workspaces: readonly HeldRole[] }[],
): { id: string; name: string }[] {
  const mine = new Set(me.teams.map((t) => t.id));
  const held = [...me.workspaces, ...teams.filter((t) => mine.has(t.id)).flatMap((t) => t.workspaces)];
  const byId = new Map<string, { id: string; name: string }>();
  for (const w of held) if (w.role === "admin") byId.set(w.id, { id: w.id, name: w.name });
  return [...byId.values()].sort((a, b) => a.name.localeCompare(b.name));
}
