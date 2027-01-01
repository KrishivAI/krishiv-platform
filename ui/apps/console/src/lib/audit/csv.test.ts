// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { AUDIT_FIRST } from "../../../tests/stubs-audit";
import { allRecords, csvName, csvOf } from "./csv.ts";

const [first, second] = [AUDIT_FIRST[0]!, AUDIT_FIRST[1]!];

describe("every record of a search", () => {
  const pages = (asked: (string | undefined)[]) => (token: string | undefined) => {
    asked.push(token);
    return Promise.resolve(token ? { items: [second] } : { items: [first], next_page_token: "more" });
  };
  it("reads page after page until there is none left", async () => {
    const asked: (string | undefined)[] = [];
    expect(await allRecords(pages(asked))).toEqual({ items: [first, second], partial: false });
    expect(asked).toEqual([undefined, "more"]);
  });
  it("stops at the most a file holds, and says that there are more", async () => {
    const asked: (string | undefined)[] = [];
    expect(await allRecords(pages(asked), 1)).toEqual({ items: [first], partial: true });
    expect(asked).toHaveLength(1);
  });
});

describe("the file", () => {
  it("has a line for each record, with the ids a program needs", () => {
    const lines = csvOf([first, second], new Map()).trim().split(/\r?\n/);
    expect(lines).toHaveLength(3);
    expect(lines[0]).toMatch(/^.?"?Time/);
    expect(lines[1]).toContain("grant.create");
    expect(lines[2]).toContain("tbl_01jf0salaries");
    expect(lines[2]).toContain("NO_GRANT");
  });
  it("is named after the log and its days, and says when it is not all of them", () => {
    const [from, to] = ["2026-11-21T17:41:00.000Z", "2026-11-28T17:41:00.000Z"];
    expect(csvName("acme", from, to, false)).toBe("audit-acme-2026-11-21-2026-11-28.csv");
    expect(csvName("/org", from, to, true)).toBe("audit-org-2026-11-21-2026-11-28-partial.csv");
  });
});
