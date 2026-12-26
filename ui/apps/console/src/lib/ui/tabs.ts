// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The open tab of a page, kept in its address (`?tab=`), so a tab can be linked and opened in a new window. Without the
// part, or with one the page does not have, the first tab is open.

/** Which of `ids` the address opens: `?tab=`, else the first. Takes a `URL` or the page's read-only one. */
export function openTab<T extends string>(
  url: { searchParams: { get(name: string): string | null } },
  ids: readonly [T, ...T[]],
  param = "tab",
): T {
  const asked = url.searchParams.get(param);
  return ids.find((id) => id === asked) ?? ids[0];
}

/** The address of a tab: this page with its other query parts, except those in `drops`, which belong to one tab. The
 * first tab has no part of its own. */
export function tabHref(
  url: { pathname: string; search: string },
  id: string,
  first: string,
  drops: readonly string[] = [],
  param = "tab",
): string {
  const to = new URLSearchParams(url.search);
  for (const name of [param, ...drops]) to.delete(name);
  if (id !== first) to.set(param, id);
  const query = to.toString();
  return query === "" ? url.pathname : `${url.pathname}?${query}`;
}

/** Scrolls a row sideways, and only the row, so far that its open link (`aria-current`) is in view. */
export function showCurrent(row: HTMLElement): void {
  const link = row.querySelector<HTMLElement>("[aria-current]");
  if (!link) return;
  const around = row.getBoundingClientRect();
  const at = link.getBoundingClientRect();
  if (at.left < around.left) row.scrollLeft -= around.left - at.left;
  else if (at.right > around.right) row.scrollLeft += at.right - around.right;
}

/** Scrolls a row from its start, no further than its open link needs. Unlike `showCurrent`, the place does not depend on
 * where the row stood, so not on the order in which names, counts and the font arrived. */
function showFromStart(row: HTMLElement): void {
  const link = row.querySelector<HTMLElement>("[aria-current]");
  if (!link) return;
  const start = row.getBoundingClientRect().left - row.scrollLeft;
  const at = link.getBoundingClientRect();
  row.scrollLeft = Math.max(0, Math.min(at.left - start, at.right - start - row.clientWidth));
}

const TOUCHED = ["pointerdown", "wheel", "focusin"] as const;

/**
 * Keeps the open link of a row in view, also when another opens, a count arrives beside a name or the screen turns.
 * Once the reader has used the row, it moves only when the open link is out of view. Returns what ends it.
 */
export function followCurrent(row: HTMLElement): () => void {
  let touched = false;
  const touch = () => {
    touched = true;
  };
  for (const kind of TOUCHED) row.addEventListener(kind, touch, { once: true, passive: true });
  // An observer also reports the size it first sees, so this shows the open link at the start too.
  const sizes = new ResizeObserver(() => (touched ? showCurrent(row) : showFromStart(row)));
  const watch = () => {
    sizes.disconnect();
    for (const el of [row, ...row.children]) sizes.observe(el);
  };
  const links = new MutationObserver(watch);
  links.observe(row, { childList: true, subtree: true, attributeFilter: ["aria-current"] });
  watch();
  return () => {
    for (const kind of TOUCHED) row.removeEventListener(kind, touch);
    links.disconnect();
    sizes.disconnect();
  };
}
