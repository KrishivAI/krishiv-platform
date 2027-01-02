// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The way out when a session is over: a page with unsaved changes does not stop it to ask.
import { consolePath } from "./nav.ts";
import { tellTabs } from "./person.ts";

let over = false;
let covered = false;

/** After a sign-out: loads the sign-in page from the server, so nothing of the session stays in this tab's memory. The
 *  other tabs hear it. */
export function leaveSession(load: (path: string) => void = (path) => location.assign(path)): void {
  over = true;
  tellTabs(null);
  load(consolePath("/login"));
}

/** Loads the page anew for another person: nothing that was typed or shown for the one before stays, and no page stops
 *  it to ask. */
export function reloadForOther(load: () => void = () => location.reload()): void {
  over = true;
  load();
}

/** Notes whether the page is under the cover (`frame/SameOne.svelte`), where nobody can answer a question. */
export const pageCovered = (now: boolean): void => void (covered = now);

/** Whether nothing unsaved may hold a move to `to`: the session is over, or ended while the page was under the cover. A
 *  tab that is closed (`null`) under the cover still asks. */
export const mayNotHold = (to: Parameters<typeof leavesSession>[0]): boolean => over || (covered && leavesSession(to));

/** Whether a move to `to` leaves a session that is over or needs its second step: to one of the pages before sign-in,
 *  or anywhere once the person signed out. */
export const leavesSession = (to: { route: { id: string | null } } | null): boolean =>
  over || !!to?.route.id?.startsWith("/(public)");
