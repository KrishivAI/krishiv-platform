// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What stops a save, in words: the problem after the name of the panel or filter it is in.
import * as e from "#lib/i18n/gen/dashboards-edit.ts";
import * as m from "#lib/i18n/gen/dashboards-panel.ts";
import type { Problem } from "./check.ts";
import type { Dashboard } from "./document.ts";

const WHAT: Record<Problem["what"], () => string> = {
  title: e.problemTitle,
  panels: e.problemPanels,
  variables: e.problemVariables,
  range: e.problemRange,
  query: e.problemQuery,
  sql: e.problemSql,
  value: e.problemValue,
  across: e.problemAcross,
  series: e.problemSeries,
  place: e.problemPlace,
  name: e.problemName,
  taken: e.problemTaken,
  reserved: e.problemReserved,
  values: e.problemValues,
  default: e.problemDefault,
};

export function problemText(p: Problem, d: Dashboard): string {
  const problem = WHAT[p.what]();
  if (p.panel !== undefined)
    return e.goToPanel({ title: d.panels.find((one) => one.id === p.panel)?.title || m.untitled(), problem });
  if (p.variable !== undefined) return e.goToFilter({ n: p.variable + 1, problem });
  return e.problemOnly({ problem });
}
