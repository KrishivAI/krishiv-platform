// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The views of the Access page. Apart from `model.ts`, so the pages that share its tabs load none of its code.
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";

export type AccessTab = "people" | "groups" | "requests" | "reach";
/** In the order of the tabs. Requests is one only once the server answers its routes. */
export const ACCESS_TABS: readonly AccessTab[] = ACCESS_REQUESTS_SERVED
  ? ["people", "groups", "requests", "reach"]
  : ["people", "groups", "reach"];

/** The tab an address asks for; the names the page had before (`members`, `grants`, `explain`) still open theirs. */
export function accessTab(asked: string | null): AccessTab {
  if (asked === "grants" || asked === "explain") return "reach";
  return ACCESS_TABS.find((t) => t === asked) ?? "people";
}
