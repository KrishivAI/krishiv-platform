// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A compute's state as a word and a tone, and its size's price: the part of `model.ts` that the frame's compute
// picker shows, in a file of its own so that every page does not load the rest.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/compute-state.ts";

type ComputeState = components["schemas"]["ComputeState"];
type ComputeSize = components["schemas"]["ComputeSize"];

export type Tone = "ok" | "info" | "warn" | "err" | "plain";

export type StateView = { word: string; tone: Tone; busy: boolean };

/** The word and badge tone of a page state; a busy state's badge is `live` (it moves). */
export function stateView(state: ComputeState): StateView {
  switch (state) {
    case "running":
      return { word: m.stateRunning(), tone: "ok", busy: false };
    case "starting":
      return { word: m.stateStarting(), tone: "info", busy: true };
    case "queued":
      return { word: m.stateQueued(), tone: "info", busy: true };
    case "upgrading":
      return { word: m.stateUpgrading(), tone: "info", busy: true };
    case "stopping":
      return { word: m.stateStopping(), tone: "plain", busy: true };
    case "failed_restarting":
      return { word: m.stateFailedRestarting(), tone: "warn", busy: true };
    case "failed":
      return { word: m.stateFailed(), tone: "err", busy: false };
    case "unreachable": // a registered compute only (CS3): its health check has no answer within 90 s
      return { word: m.stateUnreachable(), tone: "err", busy: false };
    default: // "stopped"
      return { word: m.stateStopped(), tone: "plain", busy: false };
  }
}

/** `2 credits`, cloud only: null when the size has no price (open edition). */
export function price(size: ComputeSize | undefined): string | null {
  const c = size?.credits_per_hour;
  return c == null ? null : m.credits({ count: c });
}
