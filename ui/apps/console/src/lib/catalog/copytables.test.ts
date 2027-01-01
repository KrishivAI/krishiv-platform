// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { copyable, copyJob, growsBy, sameCopy, type Copy } from "./copytables";

const COPY: Copy = {
  catalog: "crm",
  schema: "sales",
  tables: ["orders", "log"],
  into: "main.raw",
  mode: "full",
  cursors: new Map([["orders", "id"]]),
  expression: "0 2 * * *",
};

describe("the job that copies tables", () => {
  it("replaces each copy, and says nothing of a column", () => {
    const job = copyJob(COPY);
    expect(job.tasks[0]?.ingest).toEqual({
      source: { catalog: "crm" },
      into: "main.raw",
      streams: [
        { table: "sales.orders", mode: "full" },
        { table: "sales.log", mode: "full" },
      ],
    });
    expect(job.triggers).toEqual([{ kind: "cron", expression: "0 2 * * *", time_zone: "UTC", overlap: "skip" }]);
  });

  it("adds only new rows by each table's own column, and accepts that late rows are missed", () => {
    const job = copyJob({ ...COPY, tables: ["orders"], mode: "append" });
    expect(job.tasks[0]?.ingest?.streams).toEqual([
      { table: "sales.orders", mode: "append", cursor: "id", late_rows: "accepted" },
    ]);
  });
});

describe("what can be copied", () => {
  it.each([
    "smallint",
    "INTEGER",
    "bigint",
    "int8",
    "numeric(20)",
    "numeric(20,0)",
    "NUMERIC(38, 0)",
    "timestamp",
    "timestamp without time zone",
    "timestamp(3) with time zone",
    "timestamptz",
    "timestamptz(6)",
  ])("%s can say which rows are new", (type) => expect(growsBy(type)).toBe(true));

  it.each(["numeric", "numeric(39,0)", "numeric(10,2)", "date", "text", "uuid", "double precision", "bigint[]"])(
    "%s cannot",
    (type) => expect(growsBy(type)).toBe(false),
  );

  it("a name with a dot cannot be given", () => {
    expect(copyable("orders")).toBe(true);
    expect(copyable("order items")).toBe(true);
    expect(copyable("orders.old")).toBe(false);
    expect(copyable(" ")).toBe(false);
  });

  it("two names that differ only in capitals are one copy", () => {
    expect(sameCopy(["orders", "log", "Orders"])).toEqual(["orders", "Orders"]);
    expect(sameCopy(["orders", "log"])).toEqual([]);
  });
});
