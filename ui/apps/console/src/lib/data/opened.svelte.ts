// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Data page tells the tree beside it.
class DataPage {
  /** The names of the table whose details are open, from the catalog down. */
  opened = $state.raw<readonly string[]>();
  /** There is nothing in Data yet: the tree would only say so a second time. */
  empty = $state(false);
}
export const dataPage = new DataPage();
