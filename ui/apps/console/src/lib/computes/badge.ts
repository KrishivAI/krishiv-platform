// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A state's badge, for every page that shows one. Apart from the computes' model, so such a page does not load the
// computes' messages with it.
import type { Tone } from "./state.ts";

/** The badge's classes for a tone (`plain` is the bare badge). */
export function badgeClass(tone: Tone): string {
  return tone === "plain" ? "k-badge" : `k-badge k-badge--${tone}`;
}
