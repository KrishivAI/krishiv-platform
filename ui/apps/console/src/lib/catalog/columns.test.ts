// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { columnsMatching } from "./columns.ts";

const column = (name: string, type: string, comment: string | null = null) => ({
  name,
  type,
  nullable: true,
  comment,
  masked: false,
});
const COLUMNS = [
  column("order_id", "bigint", "The order's key."),
  column("amount", "decimal(12,2)"),
  column("email", "string", "Where the receipt goes"),
];
const names = (search: string) => columnsMatching(COLUMNS, search).map((c) => c.name);

describe("columnsMatching", () => {
  it("keeps every column, in order, when nothing is searched for", () => {
    expect(names("  ")).toEqual(["order_id", "amount", "email"]);
  });
  it("looks in the name, the type and the comment, in any case", () => {
    expect(names("ORDER")).toEqual(["order_id"]);
    expect(names("decimal")).toEqual(["amount"]);
    expect(names("receipt")).toEqual(["email"]);
  });
  it("needs every word", () => {
    expect(names("string email")).toEqual(["email"]);
    expect(names("string amount")).toEqual([]);
  });
});
