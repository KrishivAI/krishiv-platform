// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words of a pipeline's events and of whether it may run. A value that this console does not know is shown as it is.
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/pipelines-flow.ts";
import { detailOf, type PipelineEvent } from "./events.ts";
import { runStateText } from "./runs-text.ts";

export function eventText(event: PipelineEvent): string {
  const state = detailOf(event, "state");
  switch (event.kind) {
    case "queued":
      return m.eventQueued();
    case "started":
      return m.eventStarted();
    case "ended":
      return state === undefined ? m.eventEndedPlain() : m.eventEnded({ state: runStateText(state) });
    case "full_refresh":
      return m.eventFullRefresh();
    case "dataset_state":
      return state === undefined ? event.kind : runStateText(state);
    default:
      return event.kind;
  }
}

/** What keeps a deployed pipeline from running: nothing when it is active. */
export function heldText(state: string | undefined): { word: string; note?: string; tone: Tone } | undefined {
  switch (state) {
    case undefined:
    case "active":
      return undefined;
    case "paused":
      return { word: m.paused(), note: m.pausedNote(), tone: "warn" };
    case "stopped":
      return { word: m.stopped(), note: m.stoppedNote(), tone: "warn" };
    case "awaiting_owner":
      return { word: m.awaitingOwner(), note: m.awaitingOwnerNote(), tone: "warn" };
    default:
      return { word: state, tone: "plain" };
  }
}
