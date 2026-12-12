// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The compute chosen in each workspace, shared by every picker of the tab (the frame's and the SQL editor's toolbar):
// a choice in one shows in the other at once, and is kept in the browser (prefs.ts) for the next visit. A choice
// saved in another tab (`storage` fires only in the other tabs) replaces this tab's: the pickers read the browser's
// again.
import { chosenCompute, rememberCompute } from "#lib/prefs.ts";

const chosen = $state<Record<string, string | null>>({});
let saved = $state(0);

window.addEventListener("storage", () => {
  for (const ws of Object.keys(chosen)) delete chosen[ws];
  saved++;
});

/** The stored choice of `ws` (a name, or null): this tab's choice, else what the browser kept. */
export function storedChoice(ws: string): string | null {
  void saved; // read, so another tab's choice reads the browser's again
  if (!(ws in chosen)) return chosenCompute(ws);
  return chosen[ws] ?? null;
}

export function chooseCompute(ws: string, name: string): void {
  chosen[ws] = name;
  rememberCompute(ws, name);
}
