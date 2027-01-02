// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The icon in front of a run or a step, by how it went.
import { markOf, type State } from "#lib/ui/flow/state.ts";
import type { IconName } from "#lib/ui/icons.ts";

export function stateIcon(state: State | undefined): { icon: IconName; tone?: "err" | "warn" } {
  if (state?.tone === "err") return { icon: "err", tone: "err" };
  if (state?.tone === "warn") return { icon: "warn", tone: "warn" };
  if (state?.tone === "ok") return { icon: "check" };
  // A step that did not run: the dash that the picture of the order has too.
  return { icon: state && markOf(state) === "none" ? "minus" : "jobs" };
}
