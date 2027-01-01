// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { readDashboard } from "./document.ts";
import { fixedPanels } from "./fixed.ts";

const panel = (id: string, source: object, viz: object = { type: "table" }) => ({
  id,
  title: id,
  grid: { x: 0, y: 0, w: 4, h: 4 },
  source,
  viz,
});

describe("fixedPanels", () => {
  it("names the panels whose query reads neither end of the period, and none whose query is not known", () => {
    const d = readDashboard({
      title: "Sales",
      time_range: "last_7d",
      variables: [],
      panels: [
        panel("sql", { type: "sql", sql: "SELECT 1" }),
        panel("sql-timed", { type: "sql", sql: "SELECT 1 WHERE at >= :time_from" }),
        panel("saved", { type: "saved_query", name: "late" }),
        panel("saved-timed", { type: "saved_query", name: "by_day" }),
        panel("unread", { type: "saved_query", name: "hidden" }),
        panel("text", { type: "none" }, { type: "text", markdown: "x" }),
      ],
    });
    const texts = new Map([
      ["late", { sql: "SELECT * FROM late" }],
      ["by_day", { sql: "SELECT * FROM orders WHERE day < :time_to" }],
    ]);
    expect([...fixedPanels(d, texts)]).toEqual(["sql", "saved"]);
  });
});
