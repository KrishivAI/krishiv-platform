// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which rows of a dashboard's run belong to a panel that is being changed. A run reads the version that is stored when
// it starts, which may be another person's: its rows count for a panel only when that version had the panel's query.
import type { Dashboard, DashboardRun, Panel, PanelRun } from "./document.ts";
import type { Draft } from "./drafts.svelte.ts";
import { same } from "./edit.ts";

/** What a run gives every query: the compute, the period and the variables' defaults. */
export const valuesOf = (d: Dashboard): string =>
  JSON.stringify([d.compute, d.time_range, d.variables.map((v) => [v.name, v.kind.type, v.default])]);

/** The versions read here, by their number. */
export type Versions = Readonly<Record<number, Dashboard>>;

/** The panel's part of a run; none when the version that ran is not known here, or ran it another way than `saved`. */
export function ranFor(
  run: DashboardRun | undefined,
  versions: Versions,
  saved: Dashboard,
  p: Panel,
): PanelRun | undefined {
  const ran = run && versions[run.version];
  if (!ran || valuesOf(ran) !== valuesOf(saved)) return undefined;
  if (!same(ran.panels.find((one) => one.id === p.id)?.source, p.source)) return undefined;
  return run.panels.find((one) => one.panel === p.id);
}

/** What a run of an unsaved query gives `panel`; while it starts only what it runs, so other rows go at once. */
export const draftRun = (panel: string, draft: Draft | undefined): PanelRun | undefined =>
  draft === undefined || draft.state === "parameters"
    ? undefined
    : { panel, ...(draft.state === "ran" && draft.run), saved: draft.saved };
