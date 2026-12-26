// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's health for the page gates: every level, and a check of each kind.
import { TABLE_MAINTENANCE, TABLE_MAINTENANCE_PATH } from "./maintenance-stubs";

export const TABLE_HEALTH_API = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order/health";

export const HEALTH = {
  score: 72,
  grade: "C",
  snapshot_id: "9223372036854775001",
  committed_at: "2026-11-05T08:00:00Z",
  data_files: 24_000,
  delete_files: 3_100,
  total_bytes: 50_331_648_000,
  snapshots: 412,
  manifests: 40,
  checks: [
    { check: "small_files", level: "critical", cause: null },
    { check: "many_files", level: "ok", cause: null },
    { check: "delete_files", level: "warning", cause: null },
    { check: "snapshots", level: "ok", cause: null },
    { check: "manifests", level: "ok", cause: null },
    { check: "orphan_files", level: "unknown", cause: "not_measured" },
  ],
};

export const TABLE_HEALTH = {
  [TABLE_HEALTH_API]: { json: HEALTH },
  [`GET ${TABLE_MAINTENANCE_PATH}`]: { json: TABLE_MAINTENANCE },
};
