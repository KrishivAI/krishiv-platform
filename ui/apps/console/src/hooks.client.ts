// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// A missing chunk (a release replaced the files while the tab was open) is a `404`: the page loads once from the
// server (the address being opened, for a navigation), and if that fails too the error page shows with the release
// name.
import type { HandleClientError } from "@sveltejs/kit/hooks";
import { openingOr, partLoading } from "#lib/nav.ts";
import { takeChunkReload } from "#lib/prefs.ts";

const CHUNK_FAILED = /dynamically imported module|Importing a module script failed|Failed to fetch module/i;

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
    if (loadOnce(openingOr(location.href))) event.preventDefault();
  });
}

export const handleError: HandleClientError = ({ error, event }) => {
  const text = error instanceof Error ? error.message : String(error);
  // `event.url` is the page being opened: a failed navigation loads that page, not the one it left.
  if (CHUNK_FAILED.test(text)) loadOnce(event.url.href);
  // Never the error's own text: it may hold a path or a stack.
  return { message: "error" };
};
