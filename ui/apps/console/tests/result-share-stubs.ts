// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A shared result as the stub API answers it, for `result-share.spec.ts` and its page pictures.
import { NOW } from "./stubs";

export const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
export const SHARES = `${W}/result-shares`;
export const ONE = `${SHARES}/rsh_1`;
export const COLUMNS = [
  { name: "device_id", type: "string" },
  { name: "region", type: "string" },
  { name: "late_readings", type: "bigint" },
];
export const ROWS = [
  ["dev-04417", "eu-west", "312"],
  ["dev-07730", null, "201"],
  ["dev-03302", "ap-south", "9223372036854775807"],
];
export const ASHA = { kind: "person", id: "m-1", name: "Asha Rao" };
export const MEERA = { kind: "person", id: "usr_meera", name: "Meera Kapoor" };
export const share = (state: string, extra: Record<string, unknown> = {}) => ({
  id: "rsh_1",
  title: "Late devices in November",
  state,
  shared_by: ASHA,
  people: [MEERA],
  columns: COLUMNS,
  row_count: 3,
  ran_at: NOW,
  created_at: NOW,
  ends_at: "2026-12-05T17:41:00Z",
  ...extra,
});
