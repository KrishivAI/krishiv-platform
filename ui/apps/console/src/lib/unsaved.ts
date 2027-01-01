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

/** The browser's keys for undo and redo; its other keys (reload, close) stay its own. */
const isUndo = (e: KeyboardEvent) => (e.ctrlKey || e.metaKey) && /^[zy]$/i.test(e.key);

/** What of the page `whileStill` needs. */
type Still = Pick<Document, "activeElement"> & {
  body: { inert: boolean };
  querySelectorAll: (of: "dialog[open]") => Iterable<{ inert: boolean }>;
};

/**
 * Ends the session with `end` while nothing on the page can be changed: what was typed meanwhile would go without a
 * question, as the one of `maySignOut` is answered by then. The page stays so until it is left; only a failed `end`
 * gives it back, with the focus where it was.
 */
export async function whileStill<T>(
  end: () => Promise<T>,
  page: Still = document,
  keys: EventTarget = window,
): Promise<T> {
  let focus = page.activeElement;
  while (focus?.shadowRoot?.activeElement) focus = focus.shadowRoot.activeElement;
  // The page's own keys (undo, save) work without a focus, and so does the browser's undo: it changes the last edited
  // text wherever the focus is, also in an inert page, and from its menu too.
  // The pointer and a form's submit are stopped too: a window that opens from here on is not one of `parts`.
  const stop = (e: Event) => {
    e.stopImmediatePropagation();
    if (e.type !== "keydown" || isUndo(e as KeyboardEvent)) e.preventDefault();
  };
  const held = ["keydown", "beforeinput", "pointerdown", "mousedown", "click", "submit"] as const;
  for (const type of held) keys.addEventListener(type, stop, { capture: true });
  // An open modal window does not take `inert` from the page around it.
  const parts = [page.body, ...page.querySelectorAll("dialog[open]")].filter((part) => !part.inert);
  for (const part of parts) part.inert = true;
  try {
    return await end();
  } catch (e) {
    for (const type of held) keys.removeEventListener(type, stop, { capture: true });
    for (const part of parts) part.inert = false;
    (focus as HTMLElement | null)?.focus();
    throw e;
  }
}
