// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A missing chunk (a release replaced the files while the tab was open) is a `404`: the page loads once from the
// server (the address being opened, for a navigation), and if that fails too the error page shows with the release
// name.
import type { HandleClientError } from "@sveltejs/kit/hooks";
import { serverAnswers } from "#lib/api/client.ts";
import { neededFor, openingOr, partLoading } from "#lib/nav.ts";
import { takeChunkReload } from "#lib/prefs.ts";

// The last one is Vite's own, for a chunk's stylesheet.
const CHUNK_FAILED =
  /dynamically imported module|Importing a module script failed|Failed to fetch module|Unable to preload CSS/i;

function loadOnce(target: string): boolean {
  if (!takeChunkReload(target)) return false;
  if (target === location.href) location.reload();
  else location.assign(target);
  return true;
}

if (typeof window !== "undefined") {
  window.addEventListener("vite:preloadError", (event) => {
    // A part of the open page: its place in the page says so. A navigation is loaded, whatever else is loading.
    if (partLoading() && openingOr("") === "") return;
    // Perhaps offline: `handleError` asks the server first. A browser also says "offline" on a machine with no network
    // that runs the server itself.
    if (!navigator.onLine) return;
    const target = neededFor(location.href);
    if (target !== undefined && loadOnce(target)) event.preventDefault();
  });
}

export const handleError: HandleClientError = async ({ error, event }) => {
  const text = error instanceof Error ? error.message : String(error);
  // A failed navigation loads the page being opened, not the one it left. A link's page read ahead (the pointer rests
  // on the link) also ends here, with the link's address: the open page stays.
  const target = neededFor(event.url.href);
  if (target !== undefined && CHUNK_FAILED.test(text)) {
    // Offline, a load would leave the console for the browser's own page: the error page says it instead.
    if (!navigator.onLine && !(await serverAnswers())) return { message: "offline" };
    loadOnce(target);
  }
  // Never the error's own text: it may hold a path or a stack.
  return { message: "error" };
};
