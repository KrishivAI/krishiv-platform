// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The device code a person compares with their terminal: typed codes accept lower case, spaces and a missing
// dash (device.html), and are sent in the one form the CLI prints.

/** `abcd efgh`, `ABCDEFGH` and `abcd-efgh` all become `ABCD-EFGH`; another length keeps its letters only. */
export function normalizeUserCode(typed: string): string {
  const letters = typed.toUpperCase().replace(/[^A-Z0-9]/g, "");
  return letters.length === 8 ? `${letters.slice(0, 4)}-${letters.slice(4)}` : letters;
}
