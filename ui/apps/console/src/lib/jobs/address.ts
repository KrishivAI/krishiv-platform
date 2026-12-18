// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job's address in the console. Apart from model.ts, whose words the editor's pages do not need.

/** The names the console's own pages take under `/jobs/`; the server lets a job have them. */
const PAGE_NAMES: readonly string[] = ["new", "schedule"];

/** A job's part of its address: its name, or its id when a page of the console has that name. */
export function jobSegment(job: { id: string; name: string }): string {
  return PAGE_NAMES.includes(job.name) ? job.id : job.name;
}
