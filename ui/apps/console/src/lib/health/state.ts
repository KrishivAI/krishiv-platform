// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/health-states.ts";

/** A state's word and badge tone. A part that could not be read is neither good nor bad: it has no colour. */
export function stateView(state: string): { word: string; tone: Tone } {
  switch (state) {
    case "ok":
      return { word: m.stateOk(), tone: "ok" };
    case "attention":
      return { word: m.stateAttention(), tone: "warn" };
    case "failing":
      return { word: m.stateFailing(), tone: "err" };
    case "unavailable":
      return { word: m.stateUnavailable(), tone: "plain" };
    default:
      return { word: state, tone: "plain" };
  }
}

/** A reason any part can have; one this console does not know keeps its own name. */
export function plainReason(reason: string | null | undefined): string | undefined {
  if (!reason) return undefined;
  if (reason === "timeout") return m.reasonTimeout();
  if (reason === "error") return m.reasonError();
  return m.reasonOther({ reason });
}
