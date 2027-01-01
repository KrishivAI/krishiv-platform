// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The jobs made from the queries of a workspace, by the query's path. The server does not say which job a query
// became, so this browser remembers it (`prefs.ts`): nobody else sees it.
import { DRAFT } from "./tabs.ts";

/** A job, and when it runs as it was made: said until the job itself is read. */
export type Made = {
  job: string;
  expression: string;
  /** The saved query's id: another one may get its name later. */
  query?: string;
  /** The id of the workspace the job is in: another one may get its name later. */
  ws?: string;
};
export type Jobs = Readonly<Record<string, Made>>;

/** Queries remembered in a workspace; the ones scheduled first are forgotten first. */
export const KEPT = 100;

export function parseJobs(stored: string | null): Jobs {
  let read: unknown;
  try {
    read = JSON.parse(stored ?? "{}");
  } catch {
    return {};
  }
  if (typeof read !== "object" || read === null) return {};
  return Object.fromEntries(
    Object.entries(read as Record<string, Partial<Made> | null>).filter(
      (e): e is [string, Made] => typeof e[1]?.job === "string" && typeof e[1].expression === "string",
    ),
  );
}

/** Without the new query's: its text is not stored either (`draftJobs`). */
export const storeJobs = (jobs: Jobs): string =>
  JSON.stringify(
    Object.fromEntries(
      Object.entries(jobs)
        .filter(([path]) => path !== DRAFT)
        .slice(-KEPT),
    ),
  );

export const withoutJob = (jobs: Jobs, path: string): Jobs =>
  Object.fromEntries(Object.entries(jobs).filter(([p]) => p !== path));

export const withJob = (jobs: Jobs, path: string, made: Made): Jobs => ({ ...withoutJob(jobs, path), [path]: made });

/** The query got another path, and as a saved query an id: its job goes with it. */
export function moveJob(jobs: Jobs, from: string, to: string, query?: string): Jobs {
  const made = jobs[from];
  return made && from !== to
    ? withJob(withoutJob(jobs, from), to, query === undefined ? made : { ...made, query })
    : jobs;
}
