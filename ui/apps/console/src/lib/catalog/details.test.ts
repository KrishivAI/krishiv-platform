// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { detailRows } from "./details.ts";

describe("detailRows", () => {
  const bytes = (n: number) => `${n} B`;
  const yesNo = (v: boolean) => (v ? "Yes" : "No");
  it("puts the known fields first in their order, then the rest by name, and drops nulls", () => {
    const rows = detailRows(
      { zeta: 1, stored_bytes: 5, location: "s3://b/t", format: "iceberg", owner_note: null, alpha: "x" },
      bytes,
      yesNo,
    );
    expect(rows.map((r) => r.key)).toEqual(["format", "location", "stored_bytes", "alpha", "zeta"]);
  });
  it("writes byte counts through the formatter, nested values as JSON and booleans as yes or no", () => {
    const rows = detailRows({ size_bytes: 10, managed: false, properties: { a: 1 } }, bytes, yesNo);
    expect(rows).toEqual([
      { key: "managed", value: "No" },
      { key: "size_bytes", value: "10 B" },
      { key: "properties", value: '{"a":1}' },
    ]);
  });
});
