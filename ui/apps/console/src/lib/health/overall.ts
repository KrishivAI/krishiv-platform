// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The state of a workspace's parts in one sentence, for the Health page. Apart from model.ts, so that the System page
// does not load words it never says.
import * as m from "#lib/i18n/gen/health-overall.ts";
import type { Health } from "./model.ts";

/** The whole page in one sentence. `ok` with an unreadable part says so: the server leaves such a part out of the
 * overall state. */
export function overallText(h: Pick<Health, "state" | "parts">): string {
  const sentence = overall(h.state);
  const partial = h.state !== "unavailable" && h.parts.some((p) => p.state === "unavailable");
  return partial ? `${sentence} ${m.overallPartial()}` : sentence;
}

function overall(state: string): string {
  switch (state) {
    case "ok":
      return m.overallOk();
    case "attention":
      return m.overallAttention();
    case "failing":
      return m.overallFailing();
    case "unavailable":
      return m.overallUnavailable();
    default:
      return m.overallOther({ state });
  }
}
