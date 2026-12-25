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

/** Keeps the open link of a row in view: now, and when the row or the link changes its width (a font that arrives late, a
 * turned phone). Returns what ends it, for an `$effect`. */
export function keepCurrent(row: HTMLElement): () => void {
  const sizes = new ResizeObserver(() => showCurrent(row));
  sizes.observe(row);
  for (const link of row.children) sizes.observe(link);
  showCurrent(row);
  return () => sizes.disconnect();
}
