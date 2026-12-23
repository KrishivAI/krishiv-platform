// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { recentRow, stepDone, type HomeBody, type RecentItem } from "./home";
import type { QueryRecord } from "./queries/model";

const item = (state: string, more: Partial<RecentItem> = {}): RecentItem => ({
  kind: "query",
  id: "stmt_1",
  state,
  at: "2026-11-28T17:40:40Z",
  ...more,
});
const record = { id: "k1", statement_id: "stmt_1", statement_text: "\n-- Late devices\nSELECT 1" } as QueryRecord;

describe("recentRow", () => {
  it("takes the text and the page of the query the statement ran", () => {
    expect(recentRow(item("succeeded"), [record])).toEqual({
      id: "stmt_1",
      title: "-- Late devices",
      query: "k1",
      word: "Succeeded",
      tone: "ok",
      at: "2026-11-28T17:40:40Z",
    });
  });
  it("ends a long first line", () => {
    const long = { ...record, statement_text: `SELECT ${"a".repeat(500)}` };
    const { title } = recentRow(item("running"), [long]);
    expect([title.length, title.at(-1)]).toEqual([120, "…"]);
  });
  it("names the kind and has no page when the list does not know it", () => {
    const row = recentRow(item("failed", { id: "stmt_2" }), [record]);
    expect([row.title, row.query, row.tone]).toEqual(["Query", undefined, "err"]);
    expect(recentRow(item("failed", { kind: "run" }), [record]).query).toBeUndefined();
  });
  it("has a word for every statement state and shows an unknown one as it is", () => {
    const words = ["pending", "running", "cancelled", "not_started", "paused"].map((s) => recentRow(item(s), []).word);
    expect(words).toEqual(["Queued", "Running", "Cancelled", "Not started", "paused"]);
  });
});

describe("stepDone", () => {
  it("is true only for a step with a time", () => {
    const home = {
      first_steps: {
        done: 1,
        total: 3,
        steps: [
          { step: "mcp_connected", at: "2026-11-20T09:00:00Z" },
          { step: "data_connected", at: null },
        ],
      },
    } as HomeBody;
    expect(["mcp_connected", "data_connected", "first_query"].map((s) => stepDone(home, s))).toEqual([
      true,
      false,
      false,
    ]);
    expect(stepDone(undefined, "mcp_connected")).toBe(false);
  });
});
