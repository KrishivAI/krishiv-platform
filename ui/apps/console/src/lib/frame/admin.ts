// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's pages (`/org`) and their names, for the settings' menu. Apart from `menu.ts`, so a workspace page
// does not load it (U5's 90 KB).
import * as m from "#lib/i18n/gen/admin.ts";
import type { MenuEntry } from "./menu";

/** The organization's pages (open edition): only entries whose page this console build has. */
export const ORG_MENU: readonly MenuEntry[] = [
  { id: "overview", icon: "home", path: "" },
  { id: "people", icon: "user", path: "/people" },
  { id: "teams", icon: "users", path: "/teams" },
  { id: "service-principals", icon: "key", path: "/service-principals" },
  { id: "agents", icon: "cpu", path: "/agents" },
  { id: "sign-in", icon: "lock", path: "/sign-in" },
  { id: "workspaces", icon: "layers", path: "/workspaces" },
  { id: "audit", icon: "audit", path: "/audit" },
  { id: "system", icon: "pulse", path: "/system" },
  { id: "settings", icon: "sliders", path: "/settings" },
  { id: "quotas", icon: "usage", path: "/quotas" },
  { id: "flags", icon: "code", path: "/flags" },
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
