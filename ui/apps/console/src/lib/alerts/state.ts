// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An alert's state as a word and a tone, for the list and the page.
import type { Tone } from "#lib/computes/state.ts";
import * as m from "#lib/i18n/gen/alerts.ts";

/** The word of an evaluation's state, or of an alert's. A state this console does not know is shown as it came. */
export function stateView(state: string): { word: string; tone: Tone } {
  switch (state) {
    case "ok":
      return { word: m.stateOk(), tone: "ok" };
    case "triggered":
      return { word: m.stateTriggered(), tone: "err" };
    case "no_data":
      return { word: m.stateNoData(), tone: "warn" };
    case "error":
      return { word: m.stateError(), tone: "warn" };
    case "pending":
      return { word: m.statePending(), tone: "info" };
    default:
      return { word: state, tone: "plain" };
  }
}

/** An alert that is off is not evaluated, so its last state says nothing about now. */
export const alertView = (a: { enabled: boolean; state: string }): { word: string; tone: Tone } =>
  a.enabled ? stateView(a.state) : { word: m.stateOff(), tone: "plain" };
