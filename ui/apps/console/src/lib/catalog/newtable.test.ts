// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  insideVolume,
  badValues,
  fits,
  loadableName,
  loadColumns,
  loadFormat,
  loadType,
  optionsFor,
  suggestType,
  tableNameFor,
  typesFor,
  writtenType,
  type ColumnPlan,
} from "./newtable.ts";

describe("read options", () => {
  it("guesses the format from the file's name", () => {
    expect(optionsFor("a/b.CSV")).toMatchObject({ format: "csv", sep: "," });
    expect(optionsFor("x.tsv")).toMatchObject({ format: "csv", sep: "\t" });
    expect(optionsFor("x.jsonl").format).toBe("json");
    expect(optionsFor("x.json").format).toBe("json");
    expect(optionsFor("x.parquet").format).toBe("parquet");
    expect(optionsFor("noext").format).toBe("csv");
  });

  it("offers a table only for a file whose name says it can be read", () => {
    expect(["a.csv", "b.TSV", "c.jsonl", "d.parquet"].every(loadableName)).toBe(true);
    expect(["a.csv.gz", "notes.txt", "csv", "b.csv/x"].some(loadableName)).toBe(false);
  });

  it("sends each format's own options and no other's: the server refuses a field it does not know", () => {
    expect(loadFormat(optionsFor("a.csv"))).toEqual({ type: "csv", header: true, separator: ",", encoding: "utf8" });
    expect(loadFormat({ ...optionsFor("a.tsv"), header: false })).toMatchObject({ header: false, separator: "\t" });
    expect(loadFormat({ ...optionsFor("a.json"), multiLine: true })).toEqual({ type: "json", multi_line: true });
    expect(loadFormat(optionsFor("a.parquet"))).toEqual({ type: "parquet" });
  });
});

describe("type checks", () => {
  it("integers: range, sign, no leading zero", () => {
    expect(fits("9223372036854775807", "bigint")).toBe(true);
    expect(fits("9223372036854775808", "bigint")).toBe(false);
    expect(fits("-2147483648", "int")).toBe(true);
    expect(fits("2147483648", "int")).toBe(false);
    expect(fits("02134", "bigint")).toBe(false);
    expect(fits(" 0 ", "bigint")).toBe(true);
    expect(fits("1.0", "bigint")).toBe(false);
  });

  it("decimals, doubles and booleans", () => {
    expect(fits("1240.75", "decimal(12,2)")).toBe(true);
    expect(fits("1234567890.5", "decimal(12,2)")).toBe(true);
    expect(fits("12345678901.5", "decimal(12,2)")).toBe(false);
    expect(fits(".5", "decimal(12,2)")).toBe(true);
    expect(fits("-", "decimal(12,2)")).toBe(false);
    expect(fits("abc", "decimal(12,2)")).toBe(false);
    expect(fits("1e5", "double")).toBe(true);
    expect(fits("1,5", "double")).toBe(false);
    expect(fits("Yes", "boolean")).toBe(true);
    expect(fits("maybe", "boolean")).toBe(false);
    expect(fits("anything", "string")).toBe(true);
    expect(fits("anything", "array<int>")).toBe(true);
  });

  it("dates: real calendar days only; timestamps", () => {
    expect(fits("2026-03-31", "date")).toBe(true);
    expect(fits("2026-02-30", "date")).toBe(false);
    expect(fits("0001-01-01", "date")).toBe(true);
    expect(fits("0099-02-29", "date")).toBe(false);
    expect(fits("26-03-31", "date")).toBe(false);
    // Month and day take one or two digits, the year four: Spark refuses a longer part.
    expect(fits("2026-0001-05", "date")).toBe(false);
    expect(fits("unknown", "date")).toBe(false);
    expect(fits("2026-03-31 10:15:00.123", "timestamp")).toBe(true);
    expect(fits("2026-03-31T10:15:00Z", "timestamp")).toBe(true);
    expect(fits("2026-13-31", "timestamp")).toBe(false);
    expect(fits("yesterday", "timestamp")).toBe(false);
  });

  it("counts the values a type loses and names the first, by row; NULL is not a loss, an empty text is", () => {
    const values = ["2026-01-02", null, "2026-01-05", "unknown", "2026-01-09", "n/a"];
    expect(badValues(values, "date")).toEqual({ count: 2, example: { value: "unknown", row: 4 } });
    expect(badValues(values, "string")).toEqual({ count: 0 });
    expect(badValues(["1", "  ", ""], "bigint")).toEqual({ count: 2, example: { value: "  ", row: 2 } });
  });
});

describe("suggested types", () => {
  const dates = (n: number, bad: number) => [
    ...Array.from({ length: n }, (_, i) => `2026-01-${String((i % 28) + 1).padStart(2, "0")}`),
    ...Array.from({ length: bad }, () => "unknown"),
  ];

  it("keeps what the engine read as other than text", () => {
    expect(suggestType(["1"], "bigint")).toBe("bigint");
  });

  it("proposes a type that at least 95% of the values fit", () => {
    expect(suggestType(dates(988, 12), "string")).toBe("date");
    expect(suggestType(dates(90, 10), "string")).toBe("string");
    expect(suggestType(["1", "2", null], "string")).toBe("bigint");
    expect(suggestType(["184.50", "22.00", "1240.75"], "string")).toBe("decimal(10,2)");
    expect(suggestType(["1e5", "2.5"], "string")).toBe("double");
    expect(suggestType(["true", "no"], "string")).toBe("boolean");
    expect(suggestType(["2026-01-02 10:00:00"], "string")).toBe("timestamp");
    expect(suggestType(["02134", "10001"], "string")).toBe("string");
    expect(suggestType([null, ""], "string")).toBe("string");
  });

  it("never proposes a number type that changes digits or drops a sign", () => {
    const suggested = (...values: string[]) => suggestType(values, "string");
    expect(suggested("12345678901234567890")).toBe("decimal(20,0)");
    expect(suggested("123456789012345678901234567890123456789")).toBe("string");
    // Past a double's range or below it: Infinity and 0 are not the number written.
    expect(suggested("1e400", "2.5")).toBe("string");
    expect(suggested("1e-400", "2.5")).toBe("string");
    expect(suggested("0e5", "2.5")).toBe("double");
    expect(suggested("0.1234567890123456789")).toBe("string");
    expect(suggested("1.2345678901234567e5")).toBe("string");
    expect(suggested("+4915112345678", "+4915112345679")).toBe("string");
    expect(suggested("-12", "7")).toBe("bigint");
    expect(suggested("1e30")).toBe("double");
  });
});

// Each answer is Spark 4.2.0's: `try_cast(… as timestamp)` and `try_cast(… as date)`.
describe("dates and times as Spark reads them", () => {
  it.each([
    ["2026-01-05 23:59:59", true],
    ["2026-01-05T10:15", true],
    ["2026-01-05 10:00:00+05:30", true],
    ["2026-01-05 10:00:00+0530", true],
    ["2026-01-05 10:00:00+18:00", true],
    [" 2026-01-05 10:00:00 ", true],
    ["2026-01-05 25:61", false],
    ["2026-01-05 24:00:00", false],
    ["2026-01-05 23:59:60", false],
    ["2026-01-05 10:00Z", false],
    ["2026-01-05 10:00+05:30", false],
    ["2026-01-05+05:30", false],
    ["2026-01-05 10:00:00-18:01", false],
    ["2026-01-05 10:00:00+05:60", false],
  ])("timestamp %j: %s", (value, ok) => {
    expect(fits(value, "timestamp")).toBe(ok);
  });
  it.each([
    ["5/1/2026", false],
    ["2026-1-5", true],
    ["2026-001-05", false],
    [" 2026-01-05 ", true],
  ])("date %j: %s", (value, ok) => {
    expect(fits(value, "date")).toBe(ok);
  });
});

it("a path with a . or .. part is not inside its volume", () => {
  expect(["a.csv", "in/a..b.csv", "../x.csv", "in/../../x.csv", "./a.csv"].map(insideVolume)).toEqual([
    true,
    true,
    false,
    false,
    false,
  ]);
});

describe("the columns of a load", () => {
  const placed: ColumnPlan = { name: "placed on", read: "string", type: "date" };

  it("send every column with its type; a value that does not fit stops the load unless the person chose empty", () => {
    const id: ColumnPlan = { name: "order_id", read: "bigint", type: "bigint" };
    expect(loadColumns([id, placed, { ...placed, choice: "empty" }, { ...placed, choice: "text" }])).toEqual([
      { name: "order_id", type: "bigint", misfit: "fail" },
      { name: "placed on", type: "date", misfit: "fail" },
      { name: "placed on", type: "date", misfit: "empty" },
      { name: "placed on", type: "string", misfit: "fail" },
    ]);
    expect(writtenType({ ...placed, choice: "text" })).toBe("string");
  });

  it("read as a type a load does not write get one that holds their values, or are left out", () => {
    expect(["float", "tinyint", "smallint", "timestamp_ntz", "decimal(38,2)", "date"].map(loadType)).toEqual([
      "double",
      "int",
      "int",
      "timestamp",
      "decimal(38,2)",
      "date",
    ]);
    expect(["binary", "array<int>", "struct<a:int>", "map<string,int>"].map(loadType)).toEqual(
      Array(4).fill(undefined),
    );
    expect(loadColumns([{ name: "raw", read: "binary", type: "binary" }])).toEqual([]);
    expect(typesFor("binary")).toEqual([]);
  });

  it("with fractions are not offered a whole-number type, whose cast would cut them unseen", () => {
    for (const read of ["double", "float", "decimal(10,2)"]) {
      expect(typesFor(read)).not.toContain("bigint");
      expect(typesFor(read)).not.toContain("int");
    }
    expect(typesFor("string", "decimal(10,2)")).toEqual(expect.arrayContaining(["string", "bigint", "decimal(10,2)"]));
  });
});

describe("the table's name", () => {
  it("names the table after the file", () => {
    expect(tableNameFor("incoming/Orders 2026.csv")).toBe("orders_2026");
    expect(tableNameFor("2026.csv")).toBe("t_2026");
    expect(tableNameFor("---.csv")).toBe("new_table");
    expect(tableNameFor("README")).toBe("readme");
  });
});
