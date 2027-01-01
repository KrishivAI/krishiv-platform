// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What happened to a pipeline, as its pages read it: one run's events, and the runs that worked on one dataset.
import type { components } from "#lib/api/schema.gen.ts";
import { whyText } from "./refresh-text.ts";

export type PipelineEvent = components["schemas"]["PipelineEvent"];

export const eventsOfRun = (events: readonly PipelineEvent[], run: string): PipelineEvent[] =>
  events.filter((event) => event.run === run);

/** Whether older events cannot belong to a run that was asked for at `queuedAt`. Events come newest first. */
export function reaches(events: readonly PipelineEvent[], queuedAt: string): boolean {
  const oldest = events.at(-1);
  return oldest !== undefined && Date.parse(oldest.at) < Date.parse(queuedAt);
}

function field({ detail }: PipelineEvent, name: string): unknown {
  if (typeof detail !== "object" || detail === null || !Object.hasOwn(detail, name)) return undefined;
  return (detail as Record<string, unknown>)[name];
}

/** A text field of an event's detail. The detail differs by kind, and more kinds may come. */
export function detailOf(
  event: PipelineEvent,
  name: "state" | "error_class" | "reason" | "method" | "reason_text",
): string | undefined {
  const value = field(event, name);
  return typeof value === "string" && value !== "" ? value : undefined;
}

/** Why the engine refreshed a dataset the way it did, where the event says so. */
export function whyOf(event: PipelineEvent): string | undefined {
  const codes = field(event, "reasons");
  return whyText({
    reason_text: detailOf(event, "reason_text"),
    reasons: Array.isArray(codes) ? codes.filter((code) => typeof code === "string") : undefined,
    reason: detailOf(event, "reason"),
  });
}

export type Refreshed = {
  run: string;
  at: string;
  state: string;
  errorClass?: string;
  method?: string;
  why?: string;
  fullRefresh?: string;
};

/** The runs that worked on one dataset, newest first: its last state in each, how it was refreshed and why. */
export function historyOf(events: readonly PipelineEvent[], dataset: string): Refreshed[] {
  const name = dataset.toLowerCase();
  const states = new Map<string, { seq: number; row: Refreshed }>();
  const reasons = new Map<string, string>();
  for (const event of events) {
    if (event.dataset?.toLowerCase() !== name) continue;
    const reason = event.kind === "full_refresh" ? detailOf(event, "reason") : undefined;
    if (reason !== undefined) reasons.set(event.run, reason);
    const state = event.kind === "dataset_state" ? detailOf(event, "state") : undefined;
    if (state === undefined || (states.get(event.run)?.seq ?? -1) >= event.seq) continue;
    const errorClass = detailOf(event, "error_class");
    const method = detailOf(event, "method");
    const why = whyOf(event);
    const row = {
      run: event.run,
      at: event.at,
      state,
      ...(errorClass !== undefined && { errorClass }),
      ...(method !== undefined && { method }),
      ...(why !== undefined && { why }),
    };
    states.set(event.run, { seq: event.seq, row });
  }
  return [...states.values()].map(({ row }) => {
    const fullRefresh = reasons.get(row.run);
    return { ...row, ...(fullRefresh !== undefined && { fullRefresh }) };
  });
}
