// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What only the Admin area (`/org`) needs of the frame: its menu, the
// menu's text and the organization's read. Apart from `menu.ts` and
// `session.ts`, so a workspace page does not load it (U5's 90 KB).
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/admin.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import type { MenuEntry } from "./menu";

/** The Admin area's menu (open edition): only entries whose page this console build has. The frame draws a divider
 * where the group changes: whom and what the organization has, then its records and settings. */
export const ORG_MENU: readonly MenuEntry[] = [
  { id: "overview", icon: "home", path: "", group: "work" },
  { id: "people", icon: "user", path: "/people", group: "work" },
  { id: "teams", icon: "users", path: "/teams", group: "work" },
  { id: "service-principals", icon: "key", path: "/service-principals", group: "work" },
  { id: "agents", icon: "cpu", path: "/agents", group: "work" },
  { id: "sign-in", icon: "lock", path: "/sign-in", group: "work" },
  { id: "workspaces", icon: "layers", path: "/workspaces", group: "work" },
  { id: "audit", icon: "audit", path: "/audit", group: "admin" },
  { id: "system", icon: "pulse", path: "/system", group: "admin" },
  { id: "settings", icon: "sliders", path: "/settings", group: "admin" },
  { id: "quotas", icon: "usage", path: "/quotas", group: "admin" },
  { id: "flags", icon: "code", path: "/flags", group: "admin" },
];

/** `ORG_MENU` without the page of the workspaces where there is one, or while that is not known. */
export const orgMenu = (several: boolean | undefined): readonly MenuEntry[] =>
  several ? ORG_MENU : ORG_MENU.filter((e) => e.id !== "workspaces");

const LABELS: Record<string, () => string> = {
  overview: m.overview,
  people: m.people,
  teams: m.teams,
  "service-principals": m.servicePrincipals,
  agents: m.agents,
  "sign-in": m.signIn,
  workspaces: m.workspaces,
  settings: m.settings,
  quotas: m.quotas,
  flags: m.flags,
  audit: m.audit,
  system: m.system,
};

/** The text of an entry of `ORG_MENU`. */
export const orgLabel = (id: string): string => LABELS[id]?.() ?? id;

/** The organization itself: its name in the Admin area's header. The key's second part is the subject type of the
 * organization's own events, so a rename refreshes it. */
export const organizationQuery = () => ({
  queryKey: [...keys.org(), "organization", "one"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org")),
});
