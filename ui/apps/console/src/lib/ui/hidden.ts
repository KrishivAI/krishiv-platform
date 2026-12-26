// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A modal dialog inside a tab that Back hides cannot be seen, but it still blocks the page: its owner closes it.

/**
 * Tells `change` whether the open `dialog` is out of sight with what it stands in. Returns what ends it. Call it each
 * time the dialog opens: this observer always reports once at its start, so a dialog whose tab was hidden before the
 * browser drew it is told too. One that reports only changes of size would see none.
 */
export function followHidden(dialog: HTMLDialogElement, change: (hidden: boolean) => void): () => void {
  // A closed one has no box either, and blocks nothing.
  const seen = new IntersectionObserver(() => change(dialog.open && dialog.getClientRects().length === 0));
  seen.observe(dialog);
  return () => seen.disconnect();
}
