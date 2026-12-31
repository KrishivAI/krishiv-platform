// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which runs still move. Apart from `model.ts`, which brings the words of the job pages with it: a list of
// jobs beside another page needs only this.
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import type { Job } from "./model.ts";

/** The states a run leaves again (`busy` in `runStateView`). */
const MOVING: readonly string[] = ["queued", "waiting", "running", "cancelling"];

/** Whether one of a job's last runs still moves: its row changes once that run ends. */
export const isMoving = (job: Job): boolean => !!job.recent_runs?.some((r) => MOVING.includes(r.state));

/** The `refetchInterval` of a list of jobs: read again while a run of one still moves. */
export const whileMoving = (q: { state: { data?: { pages: { items: Job[] }[] } | undefined } }): number | false =>
  q.state.data?.pages.some((p) => p.items.some(isMoving)) ? LIVE_POLL_MS : false;
