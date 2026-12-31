// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace whose menu stands beside a page outside every workspace (`/org`, `/me`).
import { lastWorkspace } from "#lib/prefs.ts";
import type { WorkspaceList } from "./several.svelte.ts";

/**
 * The workspace used last while the person still has it (past the list's first page it cannot be told, and its own
 * page answers), else their first one.
 */
export function backTo(list: WorkspaceList | undefined): string | undefined {
  if (!list) return undefined;
  const last = lastWorkspace();
  if (last !== null && (list.next_page_token || list.items.some((w) => w.name === last))) return last;
  return list.items[0]?.name ?? undefined;
}
