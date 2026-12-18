// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether a job belongs to a project. Apart from model.ts, so the Edit page does not load the run states with it.
import type { Job } from "./model.ts";

/** Whether a project deployed the job (`managed_by` is `project:…`): it changes by a deploy, not here. */
export function isManaged(job: Pick<Job, "managed_by">): boolean {
  return job.managed_by.startsWith("project:");
}
