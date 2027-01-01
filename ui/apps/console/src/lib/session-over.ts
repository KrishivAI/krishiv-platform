// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The way out when a session is over: a page with unsaved changes does not stop it to ask.
import { consolePath } from "./nav.ts";
import { tellTabs } from "./person.ts";

let over = false;

/** After a sign-out: loads the sign-in page from the server, so nothing of the session stays in this tab's memory. The
 *  other tabs hear it. */
export function leaveSession(load: (path: string) => void = (path) => location.assign(path)): void {
  over = true;
  tellTabs(null);
  load(consolePath("/login"));
}

/** Whether a move to `to` leaves a session that is over or needs its second step: to one of the pages before sign-in,
 *  or anywhere once the person signed out. */
export const leavesSession = (to: { route: { id: string | null } } | null): boolean =>
  over || !!to?.route.id?.startsWith("/(public)");
