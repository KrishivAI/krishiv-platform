// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The SQL editor's file tabs (UI1-5b): a tab is a file of My files by its path, or the workspace's new query
// (`DRAFT`, at most one) until its first save names it. The list is layout state, so the console remembers it per
// workspace (`prefs.ts`; paths only, never a query's text), and a returning person finds their tabs as they left
// them. A closed tab can be opened again from a short in-memory list. Plain functions over arrays: the page keeps
// the state, these decide it.
import { pathProblem } from "./saved.ts";

/** The new query's tab: the editor route without a file. */
export const DRAFT = "";
/** Tabs kept open; opening one more drops the oldest other tab (its file is saved, nothing is lost). */
export const MAX_TABS = 20;
/** Closed tabs that can be opened again, newest last. */
export const CLOSED_KEPT = 10;

/** `path` open: where it was if it already is, else at the end (the oldest other tab goes past `MAX_TABS`). */
export function openTab(tabs: readonly string[], path: string): string[] {
  if (tabs.includes(path)) return [...tabs];
  const next = [...tabs, path];
  return next.length > MAX_TABS ? next.slice(next.length - MAX_TABS) : next;
}

/**
 * `path` closed while `active` shows. The active tab stays unless it is the one closing; then its right neighbour
 * takes over, else its left one, and closing the last tab leaves a new query.
 */
export function closeTab(tabs: readonly string[], path: string, active: string): { tabs: string[]; next: string } {
  const i = tabs.indexOf(path);
  if (i < 0) return { tabs: [...tabs], next: active };
  const rest = tabs.filter((t) => t !== path);
  if (rest.length === 0) return { tabs: [DRAFT], next: DRAFT };
  if (path !== active) return { tabs: rest, next: active };
  return { tabs: rest, next: rest[Math.min(i, rest.length - 1)] ?? DRAFT };
}

/** A tab's file got a new path (a draft's first save, "Save as a copy"): the tab keeps its place. */
export function renameTab(tabs: readonly string[], from: string, to: string): string[] {
  const i = tabs.indexOf(from);
  if (i < 0) return [...tabs];
  const next = [...tabs];
  if (tabs.includes(to)) next.splice(i, 1);
  else next[i] = to;
  return next;
}

/** `path` was closed: it goes on top of the reopen list, once. */
export function pushClosed(closed: readonly string[], path: string): string[] {
  const next = [...closed.filter((p) => p !== path), path];
  return next.slice(Math.max(0, next.length - CLOSED_KEPT));
}

/** The newest closed tab that is not open again, and the list without it (and without any skipped). */
export function reopen(
  closed: readonly string[],
  tabs: readonly string[],
): { path: string | undefined; closed: string[] } {
  const rest = [...closed];
  while (rest.length > 0) {
    const path = rest.pop();
    if (path !== undefined && !tabs.includes(path)) return { path, closed: rest };
  }
  return { path: undefined, closed: rest };
}

/** The tabs as `prefs.ts` keeps them: the open paths in order and the one that showed last. */
export type Remembered = { tabs: string[]; active: string | undefined };

/** The stored form of `tabs` with `active` showing. */
export function storeTabs(tabs: readonly string[], active: string): string {
  return JSON.stringify({ tabs, active });
}

/**
 * The remembered tabs: paths the catalog's rules allow (or the new query), once each, at most `MAX_TABS`; `active`
 * only when it is one of them. Anything else reads as nothing remembered.
 */
export function parseTabs(raw: string | null): Remembered {
  const none: Remembered = { tabs: [], active: undefined };
  if (raw === null) return none;
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return none;
  }
  if (typeof value !== "object" || value === null) return none;
  const o = value as { tabs?: unknown; active?: unknown };
  if (!Array.isArray(o.tabs)) return none;
  const tabs: string[] = [];
  for (const v of o.tabs) {
    if (typeof v !== "string" || tabs.includes(v)) continue;
    if (v !== DRAFT && pathProblem(v) !== null) continue;
    tabs.push(v);
  }
  const kept = tabs.slice(0, MAX_TABS);
  const active = typeof o.active === "string" && kept.includes(o.active) ? o.active : undefined;
  return { tabs: kept, active };
}

/** The index a roving-tabindex key moves to among `n` tabs (Arrow keys wrap, Home and End go to the ends). */
export function indexAfterKey(i: number, n: number, key: string): number | null {
  if (n === 0) return null;
  if (key === "ArrowRight") return (i + 1) % n;
  if (key === "ArrowLeft") return (i + n - 1) % n;
  if (key === "Home") return 0;
  if (key === "End") return n - 1;
  return null;
}
