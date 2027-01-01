// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// "Copy tables": the job that copies tables of a registered database on a schedule, and which tables and columns it can
// take. The server checks the same rules again (`docs/reference/jobs/ingest-tasks.md`).
import type { JobDefinition } from "#lib/jobs/form.ts";

/** How each run fills a copy: all rows again, or only the rows above the highest value copied so far. */
export type CopyMode = "full" | "append";

/** The repeats the page offers; any other schedule is set in the job afterwards. */
export const COPY_REPEATS = ["hourly", "daily", "weekdays"] as const;

/** The server takes a name with dots apart, so a name that has one cannot be given to it. */
export const copyable = (name: string): boolean => name.trim() !== "" && !name.includes(".");

const INTEGER = /^(smallint|integer|bigint|int|int2|int4|int8)$/;
const WHOLE_DECIMAL = /^(?:numeric|decimal)\((\d+)(?:,0)?\)$/;
const TIMESTAMP = /^(timestamp(\(\d\))?( with(out)? time zone)?|timestamptz(\(\d\))?)$/;

/** Whether a column of this type, as PostgreSQL writes it, can say which rows are new. */
export function growsBy(type: string): boolean {
  const word = type.trim().toLowerCase().replace(/\s+/g, " ").replace(/ ?([(),]) ?/g, "$1").replace(")with", ") with");
  const digits = Number(WHOLE_DECIMAL.exec(word)?.[1] ?? 0);
  return INTEGER.test(word) || TIMESTAMP.test(word) || (digits >= 1 && digits <= 38);
}

/** The chosen names whose copies would be one table: a table's name does not tell capitals from small letters. */
export function sameCopy(names: readonly string[]): string[] {
  const folded = names.map((n) => n.toLowerCase());
  return names.filter((_, i) => folded.indexOf(folded[i] ?? "") !== folded.lastIndexOf(folded[i] ?? ""));
}

export type Copy = {
  /** The registered database's catalog, and the schema in it. */
  catalog: string;
  schema: string;
  tables: readonly string[];
  /** `catalog.schema` the copies go to. */
  into: string;
  mode: CopyMode;
  /** `append` only: the column of each table that says which rows are new. */
  cursors: ReadonlyMap<string, string>;
  /** Cron text, in UTC. */
  expression: string;
};

/** The definition of the job that makes the copies. */
export function copyJob(copy: Copy): JobDefinition {
  const streams = copy.tables.map((name) => {
    const table = `${copy.schema}.${name}`;
    return copy.mode === "full"
      ? { table, mode: "full" }
      : { table, mode: "append", cursor: copy.cursors.get(name), late_rows: "accepted" };
  });
  return {
    tasks: [
      {
        key: "copy",
        kind: "ingest",
        ingest: { source: { catalog: copy.catalog }, into: copy.into, streams },
        after: [],
        retries: 0,
        retry_backoff_seconds: 30,
        timeout_seconds: null,
      },
    ],
    triggers: [{ kind: "cron", expression: copy.expression, time_zone: "UTC", overlap: "skip" }],
    parameters: {},
    timeout_seconds: null,
    compute: "auto",
  };
}
