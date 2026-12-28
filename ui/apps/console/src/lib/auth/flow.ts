// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where a sign-in step leads: `signed_in` opens the page the person came for, `second_step` asks for one of the steps the
// person has enrolled (`second_steps`; an answer without the list leaves the page to offer both), `enrol` (a
// restricted session) adds a second step before any other page. A state this console does not know is told, never
// guessed.
import type { components } from "#lib/api/schema.gen.ts";

export type SignIn = components["schemas"]["SignIn"];

/** What a sign-in page shows next for an answer. */
export type Stage =
  { kind: "signed_in" } | { kind: "second_step"; steps?: readonly string[] } | { kind: "enrol" } | { kind: "unknown" };

export function stageOf(step: SignIn): Stage {
  switch (step.state) {
    case "signed_in":
      return { kind: "signed_in" };
    case "second_step":
      return step.second_steps?.length ? { kind: "second_step", steps: step.second_steps } : { kind: "second_step" };
    case "enrol":
      return { kind: "enrol" };
    default:
      return { kind: "unknown" };
  }
}

/**
 * Which second steps the page offers. No list, or one that names only steps this console does not know, offers both:
 * the server refuses what does not fit, and a person must not meet a page without a way on.
 */
export function offered(steps: readonly string[] | undefined): { app: boolean; passkey: boolean } {
  const app = steps?.includes("totp") ?? false;
  const passkey = steps?.includes("passkey") ?? false;
  return app || passkey ? { app, passkey } : { app: true, passkey: true };
}
