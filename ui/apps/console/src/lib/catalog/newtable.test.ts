// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  insideVolume,
  badValues,
  fits,
  optionsFor,
  previewText,
  readFilesCall,
  selectList,
  sqlString,
  suggestType,
  tableNameFor,
  targetText,
  volumePath,
  writtenType,
  type ColumnPlan,
} from "./newtable.ts";

const CSV = optionsFor("orders.csv");

describe("read options and read_files", () => {
  it("guesses the format from the file's name", () => {
    expect(optionsFor("a/b.CSV")).toMatchObject({ format: "csv", sep: "," });
    expect(optionsFor("x.tsv")).toMatchObject({ format: "csv", sep: "\t" });
    expect(optionsFor("x.jsonl").format).toBe("json");
    expect(optionsFor("x.json").format).toBe("json");
    expect(optionsFor("x.parquet").format).toBe("parquet");
    expect(optionsFor("noext").format).toBe("csv");
  });

  it("quotes a string as Spark reads one", () => {
    expect(sqlString("it's")).toBe("'it\\'s'");
    expect(sqlString("a\\b")).toBe("'a\\\\b'");
    expect(sqlString("\t")).toBe("'\\t'");
    expect(sqlString("a\r\nb")).toBe("'a\\r\\nb'");
  });

  it("names a volume file by /Volumes path", () => {
    expect(volumePath(["main", "raw", "landing"], "incoming/a.csv")).toBe("/Volumes/main/raw/landing/incoming/a.csv");
    expect(volumePath(["main", "raw", "landing"], "/a.csv")).toBe("/Volumes/main/raw/landing/a.csv");
  });

  it("writes each format's options and the preview's LIMIT 1000", () => {
    expect(previewText("/Volumes/m/r/l/a.csv", CSV)).toBe(
      "SELECT * FROM read_files('/Volumes/m/r/l/a.csv', format => 'csv', header => true, sep => ',', encoding => 'UTF-8') LIMIT 1000",
    );
    expect(readFilesCall("/p.tsv", { ...optionsFor("p.tsv"), header: false })).toBe(
      "read_files('/p.tsv', format => 'csv', header => false, sep => '\\t', encoding => 'UTF-8')",
    );
    expect(readFilesCall("/p.json", { ...optionsFor("p.json"), multiLine: true })).toBe(
      "read_files('/p.json', format => 'json', multiLine => true)",
    );
    expect(readFilesCall("/p.parquet", optionsFor("p.parquet"))).toBe("read_files('/p.parquet', format => 'parquet')");
  });
});

describe("type checks", () => {
  it("integers: range, sign, no leading zero", () => {
    expect(fits("9223372036854775807", "bigint", "yyyy-MM-dd")).toBe(true);
    expect(fits("9223372036854775808", "bigint", "yyyy-MM-dd")).toBe(false);
    expect(fits("-2147483648", "int", "yyyy-MM-dd")).toBe(true);
    expect(fits("2147483648", "int", "yyyy-MM-dd")).toBe(false);
    expect(fits("02134", "bigint", "yyyy-MM-dd")).toBe(false);
    expect(fits(" 0 ", "bigint", "yyyy-MM-dd")).toBe(true);
    expect(fits("1.0", "bigint", "yyyy-MM-dd")).toBe(false);
  });

  it("decimals, doubles and booleans", () => {
    expect(fits("1240.75", "decimal(12,2)", "yyyy-MM-dd")).toBe(true);
    expect(fits("1234567890.5", "decimal(12,2)", "yyyy-MM-dd")).toBe(true);
    expect(fits("12345678901.5", "decimal(12,2)", "yyyy-MM-dd")).toBe(false);
    expect(fits(".5", "decimal(12,2)", "yyyy-MM-dd")).toBe(true);
    expect(fits("-", "decimal(12,2)", "yyyy-MM-dd")).toBe(false);
    expect(fits("abc", "decimal(12,2)", "yyyy-MM-dd")).toBe(false);
    expect(fits("1e5", "double", "yyyy-MM-dd")).toBe(true);
    expect(fits("1,5", "double", "yyyy-MM-dd")).toBe(false);
    expect(fits("Yes", "boolean", "yyyy-MM-dd")).toBe(true);
    expect(fits("maybe", "boolean", "yyyy-MM-dd")).toBe(false);
    expect(fits("anything", "string", "yyyy-MM-dd")).toBe(true);
    expect(fits("anything", "array<int>", "yyyy-MM-dd")).toBe(true);
  });

  it("dates in each pattern, real calendar days only; timestamps", () => {
    expect(fits("2026-03-31", "date", "yyyy-MM-dd")).toBe(true);
    expect(fits("2026-02-30", "date", "yyyy-MM-dd")).toBe(false);
    expect(fits("0001-01-01", "date", "yyyy-MM-dd")).toBe(true);
    expect(fits("0099-02-29", "date", "yyyy-MM-dd")).toBe(false);
    expect(fits("26-03-31", "date", "yyyy-MM-dd")).toBe(false);
    // Month and day take one or two digits, the year four: Spark refuses a longer part.
    expect(fits("2026-0001-05", "date", "yyyy-MM-dd")).toBe(false);
    expect(fits("05/001/2026", "date", "dd/MM/yyyy")).toBe(false);
    expect(fits("5/1/2026", "date", "dd/MM/yyyy")).toBe(true);
    expect(fits("31/03/2026", "date", "dd/MM/yyyy")).toBe(true);
    expect(fits("03/31/2026", "date", "dd/MM/yyyy")).toBe(false);
    expect(fits("03/31/2026", "date", "MM/dd/yyyy")).toBe(true);
    expect(fits("03/31/26", "date", "MM/dd/yyyy")).toBe(false);
    expect(fits("unknown", "date", "yyyy-MM-dd")).toBe(false);
    expect(fits("2026-03-31 10:15:00.123", "timestamp", "yyyy-MM-dd")).toBe(true);
    expect(fits("2026-03-31T10:15:00Z", "timestamp", "yyyy-MM-dd")).toBe(true);
    expect(fits("2026-13-31", "timestamp", "yyyy-MM-dd")).toBe(false);
    expect(fits("yesterday", "timestamp", "yyyy-MM-dd")).toBe(false);
  });

  it("counts the values a type loses and names the first, by row; NULL is not a loss, an empty text is", () => {
    const values = ["2026-01-02", null, "2026-01-05", "unknown", "2026-01-09", "n/a"];
    expect(badValues(values, "date", "yyyy-MM-dd")).toEqual({ count: 2, example: { value: "unknown", row: 4 } });
    expect(badValues(values, "string", "yyyy-MM-dd")).toEqual({ count: 0 });
    expect(badValues(["1", "  ", ""], "bigint", "yyyy-MM-dd")).toEqual({ count: 2, example: { value: "  ", row: 2 } });
  });
});

describe("suggested types", () => {
  const dates = (n: number, bad: number) => [
    ...Array.from({ length: n }, (_, i) => `2026-01-${String((i % 28) + 1).padStart(2, "0")}`),
    ...Array.from({ length: bad }, () => "unknown"),
  ];

  it("keeps what the engine read as other than text", () => {
    expect(suggestType(["1"], "bigint", "yyyy-MM-dd")).toBe("bigint");
  });

  it("proposes a type that at least 95% of the values fit", () => {
    expect(suggestType(dates(988, 12), "string", "yyyy-MM-dd")).toBe("date");
    expect(suggestType(dates(90, 10), "string", "yyyy-MM-dd")).toBe("string");
    expect(suggestType(["1", "2", null], "string", "yyyy-MM-dd")).toBe("bigint");
    expect(suggestType(["184.50", "22.00", "1240.75"], "string", "yyyy-MM-dd")).toBe("decimal(10,2)");
    expect(suggestType(["1e5", "2.5"], "string", "yyyy-MM-dd")).toBe("double");
    expect(suggestType(["true", "no"], "string", "yyyy-MM-dd")).toBe("boolean");
    expect(suggestType(["2026-01-02 10:00:00"], "string", "yyyy-MM-dd")).toBe("timestamp");
    expect(suggestType(["02134", "10001"], "string", "yyyy-MM-dd")).toBe("string");
    expect(suggestType([null, ""], "string", "yyyy-MM-dd")).toBe("string");
  });

  it("never proposes a number type that changes digits or drops a sign", () => {
    const suggested = (...values: string[]) => suggestType(values, "string", "yyyy-MM-dd");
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

// Each answer is Spark 4.2.0's: `try_cast(… as timestamp)`, `try_cast(… as date)`, `try_to_date(…, 'd/M/yyyy')`.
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
    expect(fits(value, "timestamp", "yyyy-MM-dd")).toBe(ok);
  });
  it.each([
    ["5/1/2026", "dd/MM/yyyy", true],
    ["05/01/2026", "dd/MM/yyyy", true],
    ["5/1/2026", "MM/dd/yyyy", true],
    ["29/2/2025", "dd/MM/yyyy", false],
    ["5/1/12026", "dd/MM/yyyy", false],
    [" 5/1/2026", "dd/MM/yyyy", false],
    ["2026-1-5", "yyyy-MM-dd", true],
    ["2026-001-05", "yyyy-MM-dd", false],
    [" 2026-01-05 ", "yyyy-MM-dd", true],
  ] as const)("date %j as %s: %s", (value, pattern, ok) => {
    expect(fits(value, "date", pattern)).toBe(ok);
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

describe("statements", () => {
  const id: ColumnPlan = { name: "order_id", read: "bigint", type: "bigint" };
  const placed: ColumnPlan = { name: "placed on", read: "string", type: "date", choice: "empty" };
  const target = ["main", "sales", "orders"] as const;
  const path = "/Volumes/main/raw/landing/orders.csv";

  it("reads * when nothing changes; casts each changed column, try_ for an 'empty' choice", () => {
    expect(selectList([id], "yyyy-MM-dd")).toBe("*");
    expect(selectList([id, placed], "yyyy-MM-dd")).toBe(
      "order_id,\n       try_cast(`placed on` AS date) AS `placed on`",
    );
    expect(selectList([id, { ...placed, choice: undefined }], "dd/MM/yyyy")).toContain(
      "to_date(`placed on`, 'd/M/yyyy') AS `placed on`",
    );
    expect(selectList([placed], "dd/MM/yyyy")).toBe("try_to_date(`placed on`, 'd/M/yyyy') AS `placed on`");
    expect(selectList([placed], "MM/dd/yyyy")).toBe("try_to_date(`placed on`, 'M/d/yyyy') AS `placed on`");
    expect(selectList([{ ...placed, choice: "text" }], "yyyy-MM-dd")).toBe("*");
    expect(writtenType({ ...placed, choice: "text" })).toBe("string");
  });

  it("turns a fraction read as a number into NULL or an error, as the check says, never cuts it", () => {
    const price: ColumnPlan = { name: "price", read: "double", type: "bigint", choice: "empty" };
    expect(selectList([price], "yyyy-MM-dd")).toBe(
      "CASE WHEN price % 1 = 0 THEN try_cast(price AS bigint) END AS price",
    );
    expect(selectList([{ ...price, read: "decimal(10,2)", type: "int", choice: "stop" }], "yyyy-MM-dd")).toBe(
      "CASE WHEN price % 1 = 0 THEN CAST(price AS int) WHEN price IS NOT NULL THEN raise_error('price: not a whole number') END AS price",
    );
  });

  it("creates, appends by name or replaces", () => {
    expect(targetText(target, "create", [id], path, CSV)).toBe(
      "CREATE TABLE main.sales.orders AS\nSELECT *\nFROM read_files('/Volumes/main/raw/landing/orders.csv', format => 'csv', header => true, sep => ',', encoding => 'UTF-8')",
    );
    expect(targetText(target, "append", [id], path, CSV)).toMatch(
      /^INSERT INTO main\.sales\.orders BY NAME\nSELECT \*/,
    );
    expect(targetText(["main", "sales", "order"], "replace", [id], path, CSV)).toMatch(
      /^CREATE OR REPLACE TABLE main\.sales\.`order` AS\n/,
    );
  });

  it("names the table after the file", () => {
    expect(tableNameFor("incoming/Orders 2026.csv")).toBe("orders_2026");
    expect(tableNameFor("2026.csv")).toBe("t_2026");
    expect(tableNameFor("---.csv")).toBe("new_table");
    expect(tableNameFor("README")).toBe("readme");
  });
});
