// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The views of the Access page. Apart from `model.ts`, so the pages that share its tabs load none of its code.
export const ACCESS_TABS = ["people", "groups", "reach"] as const;
export type AccessTab = (typeof ACCESS_TABS)[number];

/** The tab an address asks for; the names the page had before (`members`, `grants`, `explain`) still open theirs. */
export function accessTab(asked: string | null): AccessTab {
  if (asked === "grants" || asked === "explain") return "reach";
  return ACCESS_TABS.find((t) => t === asked) ?? "people";
}
