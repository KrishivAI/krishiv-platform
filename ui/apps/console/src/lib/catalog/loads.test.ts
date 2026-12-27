// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { ended, loadQuery, outcomeUnknown, previewGone, type Operation } from "./loads.ts";

const AT = "2026-01-01T00:00:00Z";
// A newer server may send a state this console does not know.
const op = (state: string, more: Partial<Operation> = {}): Operation => ({
  id: "op_1",
  kind: "table.load",
  state: state as Operation["state"],
  target: { type: "volume", id: "vol_1" },
  created_at: AT,
  ...more,
});
const failed = (cls: string) =>
  op("failed", { error: { code: "unavailable", class: cls, message: "m", support_id: "s" } });

describe("a load's end", () => {
  it("is a known end state, or an end time in a state not known here", () => {
    for (const state of ["succeeded", "failed", "cancelled"]) expect(ended(op(state)), state).toBe(true);
    for (const state of ["pending", "running", "paused"]) expect(ended(op(state)), state).toBe(false);
    expect(ended(op("expired", { finished_at: AT }))).toBe(true);
    expect(ended(op("running", { finished_at: null }))).toBe(false);
    expect(ended(undefined)).toBe(false);
  });

  it("stops the reads of the operation", () => {
    const { refetchInterval } = loadQuery("ws_1", "op_1");
    expect(refetchInterval({ state: { data: op("paused") } })).toBe(1_000);
    expect(refetchInterval({ state: { data: op("expired", { finished_at: AT }) } })).toBe(false);
  });

  it("has an unknown outcome when the server says so, or in a state not known here", () => {
    expect(outcomeUnknown(failed("KRISHIV_LOAD_OUTCOME_UNKNOWN"))).toBe(true);
    expect(outcomeUnknown(op("expired", { finished_at: AT }))).toBe(true);
    for (const o of [failed("CAST_INVALID_INPUT"), op("succeeded"), op("cancelled"), op("running"), op("paused")])
      expect(outcomeUnknown(o), o.state).toBe(false);
    expect(outcomeUnknown(undefined)).toBe(false);
  });
});

it("a preview is gone when the server no longer keeps its rows, not when a read of them failed", () => {
  const error = (status: number, code: string, cls?: string) =>
    new ApiError(status, { code, class: cls, message: "m", support_id: "s" });
  expect(previewGone(error(410, "not_found", "KRISHIV_STATEMENT_EXPIRED"))).toBe(true);
  expect(previewGone(error(409, "conflict", "KRISHIV_STATEMENT_PAGE_GONE"))).toBe(true);
  expect(previewGone(error(503, "unavailable"))).toBe(false);
  expect(previewGone(new Error("network"))).toBe(false);
});
