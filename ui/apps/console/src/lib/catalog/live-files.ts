// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The files of a pipeline that copies live changes, written from the wizard's answers. They are the pipeline's own from
// then on: the editor changes them like any others. The SQL is that of the platform's ingest design, §1a.
import type { components } from "#lib/api/schema.gen.ts";
import { quotePart } from "./names.ts";
import type { CdcTable } from "./slots.ts";

export type PipelineFile = components["schemas"]["PipelineFile"];
/** The most tables that one pipeline may copy. */
export const MAX_STREAMS = 500;
/** What is added to the name of a table of events, so that it is not read as the table itself. */
const EVENTS = "_changes";

export interface Into {
  /** The pipeline's name. */
  name: string;
  catalog: string;
  schema: string;
  /** The connection's name: the SQL names it, and a renamed one must be renamed there too. */
  connection: string;
}

const literal = (text: string): string => `'${text.replaceAll("\\", "\\\\").replaceAll("'", "\\'")}'`;
/** Spark keeps a schema's names without regard to case. */
const folded = (name: string): string => name.toLowerCase();

/** A source table as the setup form reads it: a part with a dot, a quote or a space stands in double quotes. */
const sourceName = (t: CdcTable): string =>
  [t.schema, t.table].map((p) => (/[".\s]/.test(p) ? `"${p.replaceAll('"', '""')}"` : p)).join(".");

/**
 * The target of each table, in the same order: the table's own name; with its schema before it when two share that
 * name; with a number behind it when that is taken as well.
 */
export function targetNames(tables: readonly CdcTable[]): string[] {
  const count = new Map<string, number>();
  for (const t of tables) count.set(folded(t.table), (count.get(folded(t.table)) ?? 0) + 1);
  const alone = (t: CdcTable) => count.get(folded(t.table)) === 1;
  const taken = new Set(tables.filter(alone).map((t) => folded(t.table)));
  return tables.map((t) => {
    if (alone(t)) return t.table;
    const long = `${t.schema}_${t.table}`;
    let name = long;
    for (let i = 2; taken.has(folded(name)); i++) name = `${long}_${i}`;
    taken.add(folded(name));
    return name;
  });
}

const project = (into: Into): PipelineFile => ({
  path: "spark-pipeline.yml",
  // A JSON string is a YAML string, whatever is in the name.
  content: [
    `name: ${JSON.stringify(into.name)}`,
    `catalog: ${JSON.stringify(into.catalog)}`,
    `schema: ${JSON.stringify(into.schema)}`,
    "libraries:",
    "  - glob:",
    "      include: transformations/**",
    "",
  ].join("\n"),
});
const statement = (target: string, reader: string, options: readonly (readonly [string, string])[]): string =>
  [
    `CREATE STREAMING TABLE ${quotePart(target)}`,
    `AS SELECT * FROM STREAM ${reader}(`,
    options.map(([key, value]) => `  ${key} => ${literal(value)}`).join(",\n"),
    ");",
    "",
  ].join("\n");

/** One streaming table for each table of a PostgreSQL source. Without a publication Krishiv makes one for the pipeline:
 *  the SQL that names one is the SQL of a publication that is there already. */
export const postgresFiles = (
  into: Into,
  tables: readonly CdcTable[],
  publication: string | undefined,
): PipelineFile[] => {
  const targets = targetNames(tables);
  return [
    project(into),
    {
      path: "transformations/tables.sql",
      content: tables
        .map((t, i) =>
          statement(targets[i] ?? t.table, "read_cdc", [
            ["connection", into.connection],
            ["table", sourceName(t)],
            ...(publication === undefined ? [] : [["publication", publication] as const]),
          ]),
        )
        .join("\n"),
    },
  ];
};

/** What the messages of a topic are. Without a format they are taken as they arrive. */
export type TopicFormat = "plain" | "debezium";

/** A name for the table of a topic. Debezium's topics end in `schema.table`, and its rows are changes, not the table. */
export function topicTable(topic: string, format: TopicFormat): string {
  const last = topic.trim().split(".").at(-1) ?? "";
  const plain = last.replaceAll(/[^\p{L}\p{N}_]+/gu, "_");
  return plain === "" || format === "plain" ? plain : `${plain}${EVENTS}`;
}

/** One streaming table that gains a row for each message of a topic. */
export const kafkaFiles = (into: Into, topic: string, format: TopicFormat, table: string): PipelineFile[] => [
  project(into),
  {
    path: "transformations/tables.sql",
    content: statement(table, "read_kafka", [
      ["connection", into.connection],
      ["topic", topic],
      ...(format === "plain" ? [] : [["format", format] as const]),
    ]),
  },
];
