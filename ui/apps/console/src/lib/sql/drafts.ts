// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
/**
 * A new query's text until its first save makes it a file, per workspace, kept across navigation within the
 * console. Not in browser storage: SQL may hold what storage must not.
 */
export const drafts: Record<string, string> = {};

const added = new Set<(ws: string) => void>();

/** Puts `text` into the workspace's new query, under what the person already typed there: nothing is lost. */
export function addToDraft(ws: string, text: string): void {
  const typed = drafts[ws]?.trimEnd();
  drafts[ws] = typed ? `${typed}\n\n${text}` : text;
  for (const listener of added) listener(ws);
}

/**
 * Calls `listener` with the workspace each time `addToDraft` adds text, so a new query already open in an editor
 * shows it (the editor reads `drafts` only when it opens). Returns the call that stops it.
 */
export function onDraftAdded(listener: (ws: string) => void): () => void {
  added.add(listener);
  return () => added.delete(listener);
}
