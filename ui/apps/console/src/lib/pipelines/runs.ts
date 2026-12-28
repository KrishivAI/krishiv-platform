// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the pages of a pipeline's runs work out from what the server answers.

import type { components } from "#lib/api/schema.gen.ts";

export type PipelineRun = components["schemas"]["PipelineRun"];
export type DatasetRefresh = components["schemas"]["DatasetRefresh"];
export type RunPipeline = components["schemas"]["RunPipeline"];

const ENDED: ReadonlySet<string> = new Set(["completed", "failed", "cancelled"]);

/** Whether a run still waits or works. A state this console does not know counts until the run has an end. */
export function going(run: PipelineRun | undefined): boolean {
  return run !== undefined && !run.ended_at && !ENDED.has(run.state);
}

/** How long a run has worked, in milliseconds. Nothing before it starts. */
export function workedMs(run: PipelineRun, now: number): number | undefined {
  if (!run.started_at) return undefined;
  if (!run.ended_at && !going(run)) return undefined;
  const end = run.ended_at ? Date.parse(run.ended_at) : now;
  return Math.max(0, end - Date.parse(run.started_at));
}

const FIRST = ["running", "failed", "queued"];
const rank = (state: string) => (FIRST.includes(state) ? FIRST.indexOf(state) : FIRST.length);

/** The datasets of a run: running, failed and waiting ones first, each group in the server's order. */
export function ordered(refreshes: readonly DatasetRefresh[]): DatasetRefresh[] {
  return refreshes.toSorted((a, b) => rank(a.state) - rank(b.state));
}

export function firstFailed(refreshes: readonly DatasetRefresh[]): DatasetRefresh | undefined {
  return refreshes.find((d) => d.state === "failed");
}

export function skippedCount(refreshes: readonly DatasetRefresh[]): number {
  return refreshes.filter((d) => d.state === "skipped").length;
}

/**
 * The request that runs the same datasets again, never as a full refresh. Nothing when the caller sees none of the
 * datasets that were chosen: an empty choice would run the whole pipeline.
 */
export function againBody(run: PipelineRun): RunPipeline | undefined {
  if (run.all_datasets) return {};
  if (run.datasets.length === 0) return undefined;
  return { datasets: run.datasets, include_downstream: run.include_downstream };
}
