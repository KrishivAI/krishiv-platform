// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { detailOf, type QueryRecord, ranOn } from "./record.ts";

const computes = [
  { id: "cmp_01jde6x3rgf8xsrbaebxn7q37a", name: "default" },
  { id: "cmp_01jde6x3rgf8xsrbaebxn7q37b", name: "etl" },
];
const record = (compute_id: string, compute_name?: string | null) => ({ compute_id, compute_name }) as QueryRecord;

describe("the compute a record ran on (rc.1 audit: 'compute gone' while running)", () => {
  it("is found by id, and by the stored name when the record's id is the stored UUID", () => {
    expect(ranOn(computes, record("cmp_01jde6x3rgf8xsrbaebxn7q37b"))?.name).toBe("etl");
    expect(ranOn(computes, record("0193b1c2-0000-7000-8000-000000000001", "default"))?.name).toBe("default");
    const stored = [{ id: "cmp_01matecs7reh2tdg3rtgg8pepa", name: "default" }];
    expect(ranOn(stored, record("01a2b4e6-64f8-7445-a6c0-78d4208b3aca"))?.name).toBe("default");
  });

  it("is undefined when neither the id nor the name is among the computes", () => {
    expect(ranOn(computes, record("0193b1c2-0000-7000-8000-000000000001", "gone"))).toBeUndefined();
    expect(ranOn(computes, record("0193b1c2-0000-7000-8000-000000000001", null))).toBeUndefined();
    expect(ranOn(computes, undefined)).toBeUndefined();
  });
});

describe("a query's tag", () => {
  it("is the record's, or none", () => {
    expect(detailOf({ ...record("c"), query_tag: "nightly" }).query_tag).toBe("nightly");
    expect(detailOf(record("c")).query_tag).toBeNull();
  });
});
