// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where Cancel on a page that makes something leads: "+ New" opens it from anywhere.
import { afterNavigate } from "$app/navigation";

/** What this needs of a navigation. */
type Leg = { route: { id: string | null }; url: URL } | null;

/**
 * The address of the signed-in page a navigation left for another one, with its query. Undefined for the first page of
 * a tab, a page before sign-in, and a change of the same page's query.
 */
export function leftPage(from: Leg, to: Leg): string | undefined {
  if (!from?.route.id?.startsWith("/(app)/") || from.url.pathname === to?.url.pathname) return undefined;
  return from.url.pathname + from.url.search;
}

/** Call while the component is made: `path` is the page the person came from, or `otherwise()` when there is none. */
export function cameFrom(otherwise: () => string): { readonly path: string } {
  let left = $state<string>();
  afterNavigate(({ from, to }) => {
    left = leftPage(from, to) ?? left;
  });
  return {
    get path() {
      return left ?? otherwise();
    },
  };
}
