// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which requests wait for the person's answer, and how many the tab says. Apart from the list, which the Access page
// loads only when it is opened.
import type { AccessRequest } from "./queries.ts";

type Page = { items: AccessRequest[]; truncated?: boolean };

/** The open requests of other people. The server lists only those the reader may answer, and the reader's own. */
export const waiting = (items: readonly AccessRequest[], me: string): AccessRequest[] =>
  items.filter((r) => r.state === "open" && r.requester.id !== me);

/** The tab's number: none while pages are unread, and "12+" where the server stopped looking before the end. */
export function waitingCount(pages: readonly Page[], more: boolean, me: string): number | string | undefined {
  if (more) return undefined;
  const n = waiting(
    pages.flatMap((p) => p.items),
    me,
  ).length;
  return n > 0 && pages.at(-1)?.truncated ? `${n}+` : n;
}

/** The open requests of the first page, for the menu. `more` where there may be others that were not read. */
export const pageWaits = (first: Page & { next_page_token?: string | null }, me: string) => ({
  count: waiting(first.items, me).length,
  more: Boolean(first.next_page_token || first.truncated),
});

const at = (r: AccessRequest): number => Date.parse(r.created_at);

/** The time of the newest of some requests; 0 without any. */
export const newest = (items: readonly AccessRequest[]): number => Math.max(0, ...items.map(at));

/** Whether a request came after the ones on screen. */
export const isNewer = (r: AccessRequest, than: number): boolean => at(r) > than;
