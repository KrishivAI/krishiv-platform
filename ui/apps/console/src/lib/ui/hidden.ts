// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A modal dialog inside a tab that Back hides cannot be seen, but it still blocks the page: its owner closes it.

/** Tells `change` whether the open `dialog` is out of sight with what it stands in. Returns what ends it. */
export function followHidden(dialog: HTMLDialogElement, change: (hidden: boolean) => void): () => void {
  // Hidden, it has no size any more, which an observer reports. A closed one has none either, and blocks nothing.
  const sizes = new ResizeObserver(() => change(dialog.open && dialog.getClientRects().length === 0));
  sizes.observe(dialog);
  return () => sizes.disconnect();
}
