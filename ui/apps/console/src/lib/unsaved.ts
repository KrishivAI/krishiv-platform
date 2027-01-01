// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Signing out asks about unsaved work while the person is still signed in. Once the server ended the session nothing
// may hold the page (`session-over.ts`): what it shows, a new token's secret too, would stay for whoever is next.
import * as m from "./i18n/gen/frame.ts";

/** Whether to sign out: yes when nothing unsaved is lost, as the pages answer it to a closing tab, or it may be. */
export function maySignOut(
  ask: (question: string) => boolean = (question) => confirm(question),
  page: EventTarget = window,
): boolean {
  const leaving = new Event("beforeunload", { cancelable: true });
  page.dispatchEvent(leaving);
  return !leaving.defaultPrevented || ask(m.signOutUnsaved());
}
