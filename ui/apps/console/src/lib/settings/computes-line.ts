// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How a workspace's computes are, in one line: for the settings overview and the System page.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/computes-line.ts";
import { joined } from "#lib/settings/joined.ts";

type ComputeState = components["schemas"]["ComputeState"];

/** A page's one line. Only what is wrong has a tone. */
export interface Line {
  readonly text: string;
  readonly tone?: "err" | "warn";
}

/** How many computes run, stand still, start or do not work; a state this console does not know is not counted. */
export function computesLine(all: readonly { state: ComputeState }[], nf: Intl.NumberFormat): Line {
  if (all.length === 0) return { text: m.computesNone() };
  const count = (...states: ComputeState[]) => all.filter((c) => states.includes(c.state)).length;
  const broken = count("failed", "failed_restarting", "unreachable");
  const said = (n: number, text: (values: { n: string }) => string) => (n > 0 ? text({ n: nf.format(n) }) : "");
  return {
    text: joined([
      said(broken, m.notWorking),
      said(count("running"), m.runningCount),
      said(count("starting", "queued", "upgrading"), m.starting),
      said(count("stopped", "stopping"), m.stopped),
    ]),
    ...(broken > 0 && { tone: "err" as const }),
  };
}
