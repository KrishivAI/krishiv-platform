// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Apart from the computes' model and from the rules of choosing one, so that a page with one does not load the other.
import type { components } from "#lib/api/schema.gen.ts";

/** Whether only a person's Start brings it back: a run on a schedule waits in the queue until then. */
export const waitsForStart = (c: Pick<components["schemas"]["Compute"], "start_refusal">): boolean =>
  c.start_refusal === "stopped_by_user" || c.start_refusal === "crash_loop";
