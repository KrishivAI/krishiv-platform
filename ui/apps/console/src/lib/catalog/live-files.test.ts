// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { kafkaFiles, postgresFiles, targetNames, topicTable } from "./live-files.ts";

const t = (schema: string, table: string) => ({ schema, table });
const INTO = { name: "shop", catalog: "main", schema: "raw", connection: "crm" };
const sql = (files: { path: string; content: string }[]) => files.find((f) => f.path.endsWith(".sql"))?.content;

describe("the names of the copied tables", () => {
  it("are the source's own, and two that share one get their schema", () => {
    expect(targetNames([t("public", "orders"), t("public", "lines")])).toEqual(["orders", "lines"]);
    expect(targetNames([t("public", "orders"), t("old", "Orders")])).toEqual(["public_orders", "old_Orders"]);
  });
  it("never meet, also when the longer one is taken", () => {
    const names = targetNames([t("a", "b"), t("x", "b"), t("x", "a_b"), t("A", "B")]);
    expect(names).toEqual(["a_b_2", "x_b", "a_b", "A_B_3"]);
    expect(new Set(names.map((n) => n.toLowerCase())).size).toBe(names.length);
  });
});

describe("the files of a PostgreSQL source", () => {
  it("name the schema once and read each table through the connection", () => {
    const files = postgresFiles(INTO, [t("public", "orders"), t("public", "order lines")], "krishiv");
    expect(files.map((f) => f.path)).toEqual(["spark-pipeline.yml", "transformations/tables.sql"]);
    expect(files[0]?.content).toBe(
      'name: "shop"\ncatalog: "main"\nschema: "raw"\nlibraries:\n  - glob:\n      include: transformations/**\n',
    );
    expect(sql(files)).toBe(
      "CREATE STREAMING TABLE orders\nAS SELECT * FROM STREAM read_cdc(\n  connection => 'crm',\n" +
        "  table => 'public.orders',\n  publication => 'krishiv'\n);\n\n" +
        "CREATE STREAMING TABLE `order lines`\nAS SELECT * FROM STREAM read_cdc(\n  connection => 'crm',\n" +
        "  table => 'public.\"order lines\"',\n  publication => 'krishiv'\n);\n",
    );
  });
  it("name no publication when Krishiv makes it", () => {
    expect(sql(postgresFiles(INTO, [t("public", "orders")], undefined))).toBe(
      "CREATE STREAMING TABLE orders\nAS SELECT * FROM STREAM read_cdc(\n  connection => 'crm',\n" +
        "  table => 'public.orders'\n);\n",
    );
  });
  it("keep a name from ending its text", () => {
    const files = postgresFiles(
      { ...INTO, name: 'a"\nstorage: x', connection: "o'brien\\" },
      [t("s.1", 'a"b`c')],
      "p'); DROP",
    );
    expect(files[0]?.content.split("\n")[0]).toBe(String.raw`name: "a\"\nstorage: x"`);
    expect(sql(files)).toContain(String.raw`connection => 'o\'brien\\'`);
    expect(sql(files)).toContain(`table => '"s.1"."a""b\`c"'`);
    expect(sql(files)).toContain(String.raw`publication => 'p\'); DROP'`);
    expect(sql(files)).toContain('CREATE STREAMING TABLE `a"b``c`');
  });
});

describe("the files of a Kafka topic", () => {
  it("call a table of changes one", () => {
    expect(topicTable("shop.public.orders", "debezium")).toBe("orders_changes");
    expect(topicTable("web-clicks", "plain")).toBe("web_clicks");
    expect(topicTable(" ", "debezium")).toBe("");
    expect(sql(kafkaFiles(INTO, "shop.public.orders", "debezium", "orders_changes"))).toBe(
      "CREATE STREAMING TABLE orders_changes\nAS SELECT * FROM STREAM read_kafka(\n  connection => 'crm',\n" +
        "  topic => 'shop.public.orders',\n  format => 'debezium'\n);\n",
    );
    expect(sql(kafkaFiles(INTO, "clicks", "plain", "clicks"))).not.toContain("format");
  });
});
