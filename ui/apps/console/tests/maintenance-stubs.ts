// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The cleanup settings of a workspace and of a table, for the specs and the page gates.
const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
export const WORKSPACE_MAINTENANCE_PATH = `${WS}/maintenance`;
export const TABLE_MAINTENANCE_PATH = `${WS}/tables/tbl_order/maintenance`;

/** The workspace keeps snapshots for 30 days; the rest is the default. */
export const WORKSPACE_MAINTENANCE = {
  version: 1,
  can_change: true,
  applies: true,
  snapshot_expiry: {
    enabled: { value: true, source: "default", inherited: true },
    keep_days: { value: 30, source: "workspace", inherited: 7, floor: 1, ceiling: 3650 },
    keep_last: { value: 1, source: "default", inherited: 1, floor: 1, ceiling: 10_000 },
  },
  orphans: {
    enabled: { value: false, source: "default", inherited: false },
    older_than_days: { value: 7, source: "default", inherited: 7, floor: 7, ceiling: 3650 },
  },
};

/** The table keeps its newest five snapshots, and inherits the rest. */
export const TABLE_MAINTENANCE = {
  ...WORKSPACE_MAINTENANCE,
  version: 4,
  snapshot_expiry: {
    ...WORKSPACE_MAINTENANCE.snapshot_expiry,
    keep_days: { ...WORKSPACE_MAINTENANCE.snapshot_expiry.keep_days, inherited: 30 },
    keep_last: { value: 5, source: "table", inherited: 1, floor: 1, ceiling: 10_000 },
  },
};
