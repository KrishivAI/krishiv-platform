// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The run page's parts from a run's attempts and its version's tasks: the graph, the timeline, and what is chosen.
import * as m from "#lib/i18n/gen/jobs.ts";
import * as run from "#lib/i18n/gen/jobs-run.ts";
import type { GraphEdge, GraphNode } from "#lib/ui/flow/graph.ts";
import type { State } from "#lib/ui/flow/state.ts";
import type { Bar, TimelineRow } from "#lib/ui/flow/timeline.ts";
import { attemptStateView, type Attempt, type TaskDef } from "./model.ts";
import { runTasks, type RunTask } from "./run-tasks.ts";
import { longText } from "./when.ts";

/** How long an ended attempt took, in words; none while it moves or when it never started. */
export function attemptTook(a: Attempt, locale?: string): string | undefined {
  const from = Date.parse(a.started_at ?? "");
  const to = Date.parse(a.ended_at ?? "");
  return Number.isFinite(from) && Number.isFinite(to) ? longText(Math.max(0, to - from), locale) : undefined;
}

/** What the address says is open: `task=`, and `attempt=<repair pass>.<attempt>` for one that is not the newest. */
export type RunView = { task?: string; attempt?: { pass: number; attempt: number } };

export function parseRunView(params: Pick<URLSearchParams, "get">): RunView {
  const task = params.get("task") || undefined;
  const found = /^(\d{1,9})\.(\d{1,9})$/.exec(params.get("attempt") ?? "");
  if (!task || !found) return { task };
  return { task, attempt: { pass: Number(found[1]), attempt: Number(found[2]) } };
}

export function runViewSearch({ task, attempt }: RunView): string {
  if (!task) return "";
  const search = new URLSearchParams({ task });
  if (attempt) search.set("attempt", `${attempt.pass}.${attempt.attempt}`);
  return `?${search}`;
}

/**
 * The attempt whose log shows: the one asked for while the task has it, else the newest that began. An address that
 * names another task asks for nothing of this one.
 */
export function shownAttempt(task: RunTask, view: RunView): Attempt {
  const asked = task.key === view.task ? view.attempt : undefined;
  const same = (a: Attempt) => a.repair_pass === asked?.pass && a.attempt === asked.attempt;
  return task.attempts.find(same) ?? task.attempts.find((a) => a.started_at) ?? task.latest;
}

/**
 * The run's tasks as a graph: those of its version in their order, then any the run has beside them. A task with no
 * attempt has not started, or did not run when the run is `over`. An edge from a condition says which branch it is.
 */
export function runGraph(
  defined: readonly TaskDef[],
  tasks: readonly RunTask[],
  over: boolean,
  took: (a: Attempt) => string | undefined,
): { nodes: GraphNode[]; edges: GraphEdge[] } {
  const ran = new Map(tasks.map((t) => [t.key, t.latest]));
  const known = new Set(defined.map((t) => t.key));
  const keys = [...known, ...tasks.map((t) => t.key).filter((k) => !known.has(k))];
  const nodes = keys.map((key): GraphNode => {
    const latest = ran.get(key);
    if (!latest)
      return { id: key, title: key, state: { word: over ? run.taskDidNotRun() : run.taskNotStarted(), tone: "plain" } };
    return { id: key, title: key, state: attemptStateView(latest.state), under: took(latest) };
  });
  const edges = defined.flatMap((t) =>
    (t.after ?? [])
      .filter((from) => known.has(from))
      .map((from): GraphEdge => {
        // A step may be named `constructor`, which every object has.
        const branch = t.when && Object.hasOwn(t.when, from) ? t.when[from] : undefined;
        const label = branch === undefined ? {} : { label: branch ? run.branchTrue() : run.branchFalse() };
        return { from, to: t.key, ...label };
      }),
  );
  return { nodes, edges };
}

/** The timeline's rows: each task that started, by its first start, with a bar for each attempt that started. */
export function timelineRows(tasks: readonly RunTask[], href: (task: string) => string): TimelineRow[] {
  const rows = tasks.flatMap((t) => {
    const bars = [...t.attempts].reverse().flatMap((a): Bar[] => {
      const from = Date.parse(a.started_at ?? "");
      if (Number.isNaN(from)) return [];
      const to = Date.parse(a.ended_at ?? "");
      return [
        {
          from,
          ...(Number.isNaN(to) ? {} : { to }),
          title: m.attemptTitle({ n: a.attempt }),
          state: attemptStateView(a.state),
        },
      ];
    });
    if (bars.length === 0) return [];
    const note = bars.length > 1 ? { note: run.attemptCount({ count: bars.length }) } : {};
    return [{ id: t.key, title: t.key, href: href(t.key), state: attemptStateView(t.latest.state), ...note, bars }];
  });
  const start = (r: TimelineRow) => Math.min(...r.bars.map((b) => b.from));
  return rows.sort((a, b) => start(a) - start(b) || a.title.localeCompare(b.title));
}

/** How many of a job's last runs its page shows by task. */
export const GRID_RUNS = 20;

/** Each task's state in one run: that of its newest attempt. */
export function gridCells(attempts: readonly Attempt[]): Map<string, State> {
  return new Map(runTasks(attempts).map((task) => [task.key, attemptStateView(task.latest.state)]));
}

/** The grid's rows: the job's tasks now, in its order, then those only older runs had. */
export function gridTasks(
  now: readonly string[],
  runs: readonly Map<string, State>[],
): { id: string; title: string }[] {
  const keys = new Set([...now, ...runs.flatMap((cells) => [...cells.keys()])]);
  return [...keys].map((key) => ({ id: key, title: key }));
}
