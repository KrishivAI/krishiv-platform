// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's commits and their statistics for the page gates: five commits, one of which recorded no row count.
const TABLE = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tables/tbl_order";

const stat = (id: number, total_records: number | null, added_records: number | null) => ({
  id,
  committed_at: `2026-11-0${id}T08:00:00Z`,
  snapshot_id: "9223372036854775001",
  inconsistent: false,
  moved: null,
  operation: "append",
  total_records,
  added_records,
  deleted_records: 0,
  total_position_deletes: 0,
  total_equality_deletes: 0,
  total_bytes: total_records === null ? null : total_records * 210,
});

const commit = (id: number) => ({
  id,
  committed_at: `2026-11-0${id}T08:00:00Z`,
  committed_by: "usr_asha",
  operation: "append",
  snapshot_id: "9223372036854775001",
  restore_statement: `RESTORE TABLE main.sales.order TO VERSION AS OF ${id}`,
});

export const TABLE_HISTORY = {
  [`${TABLE}/commits`]: { json: { items: [5, 4, 3, 2, 1].map(commit) } },
  [`${TABLE}/stats`]: {
    json: {
      items: [
        stat(5, 1_460_000, 60_000),
        stat(4, 1_400_000, 150_000),
        stat(3, null, null),
        stat(2, 1_200_000, 200_000),
        stat(1, 1_000_000, 1_000_000),
      ],
    },
  },
};
