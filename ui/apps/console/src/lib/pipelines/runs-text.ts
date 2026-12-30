// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words and tones of the states of a run and of its datasets. A state this console does not know shows as it is.

import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/pipelines-runs.ts";

const STATES: Readonly<Record<string, { tone: Tone; text: () => string }>> = {
  queued: { tone: "plain", text: m.stateQueued },
  waiting: { tone: "warn", text: m.stateWaiting },
  initializing: { tone: "info", text: m.stateInitializing },
  resolving: { tone: "info", text: m.stateResolving },
  running: { tone: "info", text: m.stateRunning },
  completed: { tone: "ok", text: m.stateCompleted },
  failed: { tone: "err", text: m.stateFailed },
  cancelled: { tone: "plain", text: m.stateCancelled },
  skipped: { tone: "warn", text: m.stateSkipped },
  not_selected: { tone: "plain", text: m.stateNotSelected },
};
const known = (state: string) => (Object.hasOwn(STATES, state) ? STATES[state] : undefined);

export const runStateText = (state: string): string => known(state)?.text() ?? state;
export const runStateTone = (state: string): Tone => known(state)?.tone ?? "plain";

const WAITS: Readonly<Record<string, () => string>> = {
  previous_run: m.waitPrevious,
  compute_unreachable: m.waitCompute,
  start_unconfirmed: m.waitUnconfirmed,
  engine_not_ready: m.waitEngineNotReady,
  start_refused: m.waitStartRefused,
  start_unanswered: m.waitStartUnanswered,
  deploying: m.waitDeploying,
  dataset_held: m.waitDatasetHeld,
};

/** Why a run waits, as a sentence. A reason this console does not know shows as it is. */
export function waitText(reason: string | null | undefined): string | undefined {
  if (!reason) return undefined;
  return (Object.hasOwn(WAITS, reason) ? WAITS[reason]?.() : undefined) ?? reason;
}
