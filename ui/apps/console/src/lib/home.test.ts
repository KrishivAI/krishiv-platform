// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { AlertObject } from "./alerts/document";
import { agoText, attentionRows, recentRow, runningRows, stepDone, type HomeBody, type RecentItem } from "./home";
import type { Run } from "./jobs/model";
import type { QueryRecord } from "./queries/model";

const AT = "2026-11-28T17:40:40Z";
const item = (more: Partial<RecentItem> = {}): RecentItem => ({
  kind: "query",
  id: "stmt_1",
  state: "succeeded",
  at: AT,
  ...more,
});
const record = {
  id: "k1",
  statement_id: "stmt_1",
  statement_text: "\n-- Late devices\nSELECT 1",
  state: "running",
  compute_name: "default",
  started_at: AT,
} as QueryRecord;
const run = { id: "run_1", job_id: "job_1", job_name: "daily", state: "running", started_at: AT } as Run;

describe("recentRow", () => {
  it("takes the text and the page of the query the statement ran", () => {
    expect(recentRow(item(), [record])).toEqual({
      id: "stmt_1",
      title: "-- Late devices",
      kind: "Query",
      at: AT,
      target: { kind: "query", query: "k1" },
    });
  });
  it("ends a long first line", () => {
    const { title } = recentRow(item(), [{ ...record, statement_text: `SELECT ${"a".repeat(500)}` }]);
    expect([title.length, title.at(-1)]).toEqual([120, "…"]);
  });
  it("has the kind as its name and no page when the list does not know it", () => {
    expect(recentRow(item({ id: "stmt_2" }), [record])).toEqual({
      id: "stmt_2",
      title: "Query",
      kind: "Query",
      at: AT,
    });
    expect(recentRow(item({ kind: "run" }), [record])).toMatchObject({ title: "Job run", kind: "Job run" });
  });
});

describe("attentionRows", () => {
  const alert = (id: string, state: string, enabled: boolean, state_since: string) =>
    ({ id, name: id, state, enabled, state_since, document: {} }) as unknown as AlertObject;
  it("has the firing alerts that are on, newest first, then the failed runs", () => {
    const rows = attentionRows(
      [
        alert("old", "triggered", true, "2026-11-28T10:00:00Z"),
        alert("fine", "ok", true, AT),
        alert("off", "triggered", false, AT),
        alert("new", "triggered", true, AT),
      ],
      [item({ kind: "run", id: "run_1", state: "failed" }), item({ kind: "run", id: "run_9", state: "failed" })],
      [run],
    );
    expect(rows.map((r) => r.what)).toEqual(["Alert: new", "Alert: old", "Job run: daily", "Job run"]);
    expect(rows[2]).toMatchObject({ word: "Failed", tone: "err", target: { kind: "run", job: "job_1", run: "run_1" } });
    expect(rows[3]?.target).toBeUndefined();
  });
});

describe("runningRows", () => {
  it("shows a query of a run that is shown once, as the run", () => {
    const other = { ...record, id: "k2", job_run_id: "run_1" };
    const elsewhere = { ...record, id: "k3", job_run_id: "run_2" };
    expect(runningRows([record, other, elsewhere], [run]).map((r) => r.id)).toEqual(["run_1", "k1", "k3"]);
  });
  it("has the compute of a query and no start before it starts", () => {
    const [row] = runningRows([{ ...record, state: "queued", started_at: null } as QueryRecord], []);
    expect(row).toMatchObject({ title: "-- Late devices", word: "Queued", on: "default" });
    expect(row).not.toHaveProperty("since");
  });
});

describe("agoText", () => {
  it("counts whole minutes, hours and days", () => {
    const now = Date.parse(AT);
    const ago = (ms: number) => agoText(new Date(now - ms).toISOString(), now, "en");
    expect([59_999, 60_000, 3_599_999, 7_200_000, 86_400_000, 259_200_000].map(ago)).toEqual([
      "now",
      "1 minute ago",
      "59 minutes ago",
      "2 hours ago",
      "yesterday",
      "3 days ago",
    ]);
    // A server clock a little ahead.
    expect(ago(-5000)).toBe("now");
    expect(agoText("soon", now, "en")).toBe("");
  });
});

describe("stepDone", () => {
  it("is true only for a step with a time", () => {
    const steps = [
      { step: "mcp_connected", at: "2026-11-20T09:00:00Z" },
      { step: "data_connected", at: null },
    ];
    const home = { first_steps: { done: 1, total: 3, steps } } as HomeBody;
    expect(["mcp_connected", "data_connected", "first_query"].map((s) => stepDone(home, s))).toEqual([
      true,
      false,
      false,
    ]);
    expect(stepDone(undefined, "mcp_connected")).toBe(false);
  });
});
