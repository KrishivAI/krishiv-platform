// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pipelines' words. A state, a source or a kind this page does not know shows as the server's own text.
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/pipelines.ts";
import * as e from "#lib/i18n/gen/pipelines-edit.ts";
import type { PathProblem } from "./model.ts";

const STATES: Readonly<Record<string, { tone: Tone; text: () => string }>> = {
  saved: { tone: "plain", text: m.stateSaved },
  pending: { tone: "info", text: m.statePending },
  needs_decision: { tone: "warn", text: m.stateNeedsDecision },
  failed: { tone: "err", text: m.stateFailed },
  live: { tone: "ok", text: m.stateLive },
  superseded: { tone: "plain", text: m.stateSuperseded },
  diverged: { tone: "warn", text: m.stateDiverged },
};

export const stateText = (state: string): string =>
  (Object.hasOwn(STATES, state) ? STATES[state]?.text() : undefined) ?? state;
export const stateTone = (state: string): Tone =>
  (Object.hasOwn(STATES, state) ? STATES[state]?.tone : undefined) ?? "plain";

/** What saved a version: `console`, `api` or `rath:<project>@<version>`. */
export function sourceText(source: string): string {
  if (source === "console") return m.sourceConsole();
  if (source === "api") return m.sourceApi();
  const rath = /^rath:(.+)@([^@]+)$/.exec(source);
  return rath?.[1] && rath[2] ? m.sourceProject({ project: rath[1], version: rath[2] }) : source;
}

const KINDS: Readonly<Record<string, () => string>> = {
  materialized_view: e.kindMaterializedView,
  streaming_table: e.kindStreamingTable,
  sink: e.kindSink,
  temporary_view: e.kindTemporaryView,
};
const CHANGES: Readonly<Record<string, () => string>> = {
  unchanged: e.changeNone,
  options_changed: e.changeOptions,
  format_changed: e.changeFormat,
  added: e.changeAdded,
  removed: e.changeRemoved,
  definition_changed: e.changeDefinition,
  key_changed: e.changeKey,
};

export const kindText = (kind: string): string => (Object.hasOwn(KINDS, kind) ? KINDS[kind]?.() : undefined) ?? kind;
export const changeText = (change: string): string =>
  (Object.hasOwn(CHANGES, change) ? CHANGES[change]?.() : undefined) ?? change;

/** Why a path cannot be used, for the line under its field. */
export function pathText(problem: PathProblem): string {
  switch (problem) {
    case "empty":
      return e.pathEmpty();
    case "long":
      return e.pathLong();
    case "characters":
      return e.pathCharacters();
    case "segment":
      return e.pathSegment();
    case "ending":
      return e.pathEnding();
    default:
      return e.pathTaken();
  }
}
