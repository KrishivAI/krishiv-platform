// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What only the Admin area (`/org`) needs of the frame: its menu and the organization's read. Apart from `menu.ts` and
// `session.ts`, so a workspace page does not load it (U5's 90 KB).
import { api, body } from "#lib/api/client.ts";
import { keys } from "#lib/query.ts";
import type { MenuEntry } from "./menu";

/** The Admin area's menu (open edition): only entries whose page this console build has. */
export const ORG_MENU: readonly MenuEntry[] = [
  { id: "people", icon: "user", path: "/people", group: "admin" },
  { id: "teams", icon: "users", path: "/teams", group: "admin" },
  { id: "service-principals", icon: "key", path: "/service-principals", group: "admin" },
  { id: "sign-in", icon: "lock", path: "/sign-in", group: "admin" },
];

/** The organization itself: its name in the Admin area's header. The key's second part is the subject type of the
 * organization's own events, so a rename refreshes it. */
export const organizationQuery = () => ({
  queryKey: [...keys.org(), "organization", "one"] as const,
  queryFn: async () => body(await api.GET("/api/v1/org")),
});
