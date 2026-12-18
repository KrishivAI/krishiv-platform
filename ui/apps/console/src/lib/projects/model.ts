// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Projects pages make of the server's answers: the words and tones of a deployment's state, and how far it is.
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/projects.ts";

type Schemas = components["schemas"];
export type TargetItem = Schemas["ProjectTargetItem"];
export type Target = Schemas["ProjectTarget"];
export type Deployment = Schemas["ProjectDeployment"];

/** The word and tone of a deployment's `state` (or its `outcome`); `busy` while it is being applied. A state of a newer
    release reads as unknown. */
export function deploymentView(
  d: Pick<Deployment, "cancel_asked">,
  state: string,
): { word: string; tone: Tone; busy: boolean } {
  switch (state) {
    case "applying":
      return d.cancel_asked
        ? { word: m.stateCancelling(), tone: "warn", busy: true }
        : { word: m.stateApplying(), tone: "info", busy: true };
    case "done":
      return { word: m.stateDone(), tone: "ok", busy: false };
    case "partial":
      return { word: m.statePartial(), tone: "err", busy: false };
    case "cancelled":
      return { word: m.stateCancelled(), tone: "warn", busy: false };
    case "superseded":
      return { word: m.stateSuperseded(), tone: "plain", busy: false };
    default:
      return { word: m.stateUnknown(), tone: "plain", busy: false };
  }
}

export const applying = (d: Pick<Deployment, "state"> | null | undefined) => d?.state === "applying";

/** `sha256:9f2c…` in short: the hash's first 12 digits. */
export function shortVersion(version: string): string {
  return version.replace(/^sha256:/, "").slice(0, 12);
}

/** How long the apply took, or has taken so far (ms). */
export function deployTook(d: Pick<Deployment, "created_at" | "ended_at">, now: number): number | undefined {
  const ms = (d.ended_at ? Date.parse(d.ended_at) : now) - Date.parse(d.created_at);
  return Number.isFinite(ms) ? Math.max(0, ms) : undefined;
}

/** The person whose account is off, so that the deployment's runs may fail: who its jobs run as, else the owner. */
export function inactiveName(...people: (Schemas["ProjectPrincipal"] | null | undefined)[]): string | undefined {
  return people.find((p) => p && !p.active)?.name;
}

/** The query string of another person's row of a per-person target. */
export const personSearch = (person: string | undefined) => (person ? `?person=${encodeURIComponent(person)}` : "");
