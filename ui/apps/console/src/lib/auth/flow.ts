// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Where a sign-in step leads: `signed_in` opens the page the person came for, `second_step` asks for a code or a passkey (the answer names no list, rule 5 (a): the page
// offers both), `enrol` (a restricted session) adds a second step before any other page. A state this console does not know is told, never guessed.
import type { components } from "#lib/api/schema.gen.ts";

export type SignIn = components["schemas"]["SignIn"];

/** What a sign-in page shows next for an answer. */
export type Stage = { kind: "signed_in" } | { kind: "second_step" } | { kind: "enrol" } | { kind: "unknown" };

export function stageOf(step: SignIn): Stage {
  switch (step.state) {
    case "signed_in":
      return { kind: "signed_in" };
    case "second_step":
      return { kind: "second_step" };
    case "enrol":
      return { kind: "enrol" };
    default:
      return { kind: "unknown" };
  }
}
