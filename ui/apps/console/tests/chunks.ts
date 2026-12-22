// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// For the parts of a page whose code is loaded when they are opened: the console with that code refused.
import type { Page } from "@playwright/test";

/** The heading in the place of a part whose code did not load. */
export const NOT_LOADED = { name: "This part of the page did not load" };

/** Refuses every script the page has not loaded yet once `failing` is set. Call it before the page is opened. */
export async function refuseNewChunks(page: Page) {
  const state = { failing: false, refused: 0 };
  const loaded = new Set<string>();
  const isChunk = (url: URL) => url.pathname.startsWith("/_app/immutable/") && url.pathname.endsWith(".js");
  await page.route(isChunk, async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (!state.failing) loaded.add(path);
    if (loaded.has(path)) return route.continue();
    state.refused++;
    return route.abort();
  });
  return state;
}
