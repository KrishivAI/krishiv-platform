// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Two questions about one compute that the page of a compute asks too, apart from `only.ts` to keep that page small.
import type { Compute } from "./model.ts";

/**
 * The name the server gives a compute of kind `job` that it makes for one run: the run's id, a UUID of version 7. The
 * API does not say which run a compute was made for, so a person's is told from it by its name alone.
 */
const OF_A_RUN = /^job-[0-9a-f]{12}7[0-9a-f]{3}[89ab][0-9a-f]{15}$/;

/** A compute to choose: not one that the server made for a run or a pipeline. */
export const toChoose = (c: Pick<Compute, "kind" | "name">): boolean =>
  c.kind !== "pipeline" && !(c.kind === "job" && OF_A_RUN.test(c.name));

/** Whether only a person's Start brings it back: a run on a schedule waits in the queue until then. */
export const waitsForStart = (c: Pick<Compute, "start_refusal">): boolean =>
  c.start_refusal === "stopped_by_user" || c.start_refusal === "crash_loop";
