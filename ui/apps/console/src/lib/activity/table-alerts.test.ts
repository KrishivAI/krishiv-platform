// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { CatalogObject } from "#lib/catalog/queries.ts";
import { firedFrom, ofTable, tableRow, tablesOf, type AlertEvent } from "./table-alerts.ts";

/** The schema has the figures as an object without named fields. */
type Change = Omit<Partial<AlertEvent>, "figures"> & { figures?: Record<string, number> | undefined };
const event = ({ figures, ...more }: Change): AlertEvent => ({
  id: 7,
  kind: "table_late",
  fired_at: "2026-12-31T08:00:00Z",
  resolved_at: null,
  rule_id: "tbl_1",
  rule_name: "Late",
  subject_kind: "table",
  subject_id: "tbl_1",
  subject_hidden: false,
  ...more,
  figures: figures as AlertEvent["figures"],
});
const HOURLY = { median_interval_seconds: 3600 };
const TABLE = { id: "tbl_1", name: "a.b", full_name: "main.sales.`a.b`" } as CatalogObject;
const line = (more: Change) => tableRow(event(more), TABLE, "acme", "en").line;

describe("tableRow", () => {
  it("names the table, leads to it, and is a problem while it is open", () => {
    const r = tableRow(event({ figures: HOURLY }), TABLE, "acme", "en");
    expect(r).toMatchObject({ kind: "table", id: "7", name: "a.b", bad: true, tone: "warn" });
    expect(r.href).toBe("/w/acme/catalog/main/sales/a.b");
    expect(r.at).toBe(Date.parse("2026-12-31T08:00:00Z"));
  });

  it("is over once it was resolved, and keeps its place in time", () => {
    const r = tableRow(event({ resolved_at: "2026-12-31T09:00:00Z", figures: HOURLY }), TABLE, "acme", "en");
    expect(r.line).toBe("No new data, usually every 1 hour. No longer open");
    expect(r.bad).toBe(false);
    expect(r.tone).toBeUndefined();
    expect(r.at).toBe(Date.parse("2026-12-31T08:00:00Z"));
  });

  it("says each finding with its numbers", () => {
    expect(line({ figures: { median_interval_seconds: 604_800 } })).toBe("No new data, usually every 7 days");
    expect(line({ kind: "table_volume_drop", figures: { rows_before: 1200, rows_after: 0 } })).toBe(
      "Went from 1,200 to 0 rows",
    );
    expect(line({ kind: "table_small_load", figures: { appended_rows: 3, median_appended_rows: 900 } })).toBe(
      "3 new rows, usually 900",
    );
  });

  it("says it without numbers to whoever may not read them", () => {
    expect(line({ figures: undefined })).toBe("No new data, later than usual");
    expect(line({ kind: "table_volume_drop", figures: undefined })).toBe("Lost more than half of its rows");
    expect(line({ kind: "table_small_load", figures: undefined })).toBe("Far fewer new rows than usual");
  });

  it("still shows a finding of a rule this console does not know", () => {
    expect(line({ kind: "table_null_share", rule_name: "Empty values" })).toBe("Empty values");
    expect(line({ kind: "table_null_share", rule_name: undefined })).toBe("table null share");
  });

  it("gives a hidden table no name and no link", () => {
    const r = tableRow(event({ subject_hidden: true, subject_id: undefined }), undefined, "acme", "en");
    expect(r.name).toBe("A table you cannot see");
    expect(r.href).toBeUndefined();
  });
});

it("is read as far back as its oldest event, which may be an alert's", () => {
  const alert = event({ subject_kind: "alert", subject_id: "alr_1", fired_at: "2026-12-30T08:00:00Z" });
  expect(firedFrom([event({}), alert])).toBe(Date.parse("2026-12-30T08:00:00Z"));
  expect(firedFrom([])).toBe(0);
});

it("asks for each table's name once, and for no other subject", () => {
  const all = [event({}), event({ id: 8 }), event({ subject_kind: "alert", subject_id: "alr_1" })];
  expect(tablesOf(all)).toEqual(["tbl_1"]);
  expect(all.filter(ofTable)).toHaveLength(2);
});
