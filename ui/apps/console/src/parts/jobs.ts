// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rows and columns that the table's example pages share.
import type { TableColumn } from "#lib/ui/table.ts";

export interface Job {
  readonly id: string;
  readonly name: string;
  readonly state?: string;
  readonly owner?: string;
  /** Minutes since the last run. */
  readonly ago?: number;
  readonly runs?: number;
  readonly compute?: string;
}

const NAMES = ["orders", "Billing", "customers", "events 10", "events 2", "stock", "returns", "visits", "archive"];

/** The first `count` of nine jobs; the third has never run. */
export function jobs(count: number): Job[] {
  return NAMES.slice(0, count).map((name, i) => ({
    id: `job-${i + 1}`,
    name,
    state: i % 3 === 1 ? "Failed" : "Ready",
    owner: i % 2 ? "data team" : "finance",
    ago: i === 2 ? undefined : (i * 37) % 60,
    runs: (i * 71) % 100,
    compute: "small",
  }));
}

export const LONG: readonly Job[] = [
  {
    id: "long-1",
    name: "monthly_revenue_by_region_and_product_line_with_corrections_from_the_finance_team_final_version_2",
    state: "Waiting for approval",
    owner: "international reporting and planning",
    ago: 5,
    runs: 1_234_567,
    compute: "large",
  },
  { id: "long-2", name: "nothing else is known about this one" },
  { id: "long-3", name: "x", state: "Ready", runs: 0 },
];

const base: readonly TableColumn<Job>[] = [
  {
    id: "name",
    name: "Name",
    kind: "lead",
    show: "always",
    value: (job) => job.name,
    text: (job) => job.name,
    href: (job) => `?open=${job.id}`,
  },
  { id: "state", name: "State", kind: "state", value: (job) => job.state, text: (job) => job.state },
  { id: "owner", name: "Owner", value: (job) => job.owner, text: (job) => job.owner },
  {
    id: "ago",
    name: "Last run",
    value: (job) => (job.ago === undefined ? undefined : -job.ago),
    highFirst: true,
    text: (job) => (job.ago === undefined ? undefined : `${job.ago} min ago`),
  },
  {
    id: "runs",
    name: "Runs",
    kind: "num",
    wide: true,
    value: (job) => job.runs,
    highFirst: true,
    text: (job) => job.runs?.toLocaleString("en"),
  },
  { id: "compute", name: "Compute", show: "optional", text: (job) => job.compute },
];

export const COLUMNS = base;

/** The server sorts by the name and the last run, and by nothing else. */
export const SERVER_COLUMNS: readonly TableColumn<Job>[] = base.map((column) => ({
  ...column,
  serverSort: column.id === "name" || column.id === "ago",
}));
