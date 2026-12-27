// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The state of a run, a task or a dataset as the run parts draw it, and sizes placed as a share of their box.
import type { Attachment } from "svelte/attachments";
import type { Tone } from "#lib/computes/state.ts";

/** What `runStateView` and `attemptStateView` (jobs/model.ts) return fits as it is. */
export type State = { word: string; tone: Tone; busy?: boolean };

export type Mark = "ok" | "warn" | "err" | "run" | "wait" | "none";

/** The mark drawn for a state. Each has its own shape, so that colour never says it alone. */
export function markOf(state: State): Mark {
  if (state.tone === "ok" || state.tone === "err" || state.tone === "warn") return state.tone;
  if (state.tone === "info") return "run";
  return state.busy ? "wait" : "none";
}

/** `fraction` (0 to 1) of the box around it, set through the CSSOM for the reason in sql/cssom.ts. */
export function share(property: "left" | "width", fraction: number): Attachment<HTMLElement> {
  return (element) => {
    element.style.setProperty(property, `${Math.min(1, Math.max(0, fraction)) * 100}%`);
  };
}
