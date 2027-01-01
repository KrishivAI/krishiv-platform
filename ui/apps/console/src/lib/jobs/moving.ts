// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which runs still move. Apart from `model.ts`, which brings the words of the job pages with it: a list of
// jobs beside another page needs only this.
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { moves } from "./keys.ts";
import type { Job } from "./model.ts";

/** The server names this many of a job's runs, those queued last. */
const NAMED = 10;
/** How often a list is read again that may leave out a run that still moves. */
const SLOW_POLL_MS = 30_000;

/** Whether one of a job's last runs still moves: its row changes once that run ends. */
export const isMoving = (job: Job): boolean => !!job.recent_runs?.some((r) => moves(r.state));

/** The `refetchInterval` of a list of jobs: read again while a run of one still moves, and slowly while an older run than
 *  those the server names may: its end changes the job's last result too. */
export function whileMoving(q: { state: { data?: { pages: { items: Job[] }[] } | undefined } }): number | false {
  const jobs = q.state.data?.pages.flatMap((p) => p.items) ?? [];
  if (jobs.some(isMoving)) return LIVE_POLL_MS;
  return jobs.some((job) => (job.recent_runs?.length ?? 0) >= NAMED) ? SLOW_POLL_MS : false;
}
