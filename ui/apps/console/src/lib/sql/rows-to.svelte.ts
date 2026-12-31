// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The answers to "What happens with the rows" (`RowsTo.svelte`), and what a job of the query then runs. "Schedule" on
// the SQL page and "New job" both hold one.
import type { QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";
import { qualified } from "#lib/catalog/names.ts";
import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
import { givesRows, scheduledStatements, statementsIn, type Rows } from "./schedule-rows.ts";

/** The table that takes the rows is not there, or this person cannot open it. */
export class NoSuchTable extends Error {}

export class RowsTo {
  rows = $state<Rows>("replace");
  table = $state("");
  readonly #sql: () => string;

  constructor(sql: () => string) {
    this.#sql = sql;
  }

  /** A text that writes by itself, or gives no rows, is not asked about. */
  readonly asked = $derived.by(() => givesRows(statementsIn(this.#sql()).at(-1) ?? ""));
  readonly needsTable = $derived(this.asked && this.rows !== "check");
  readonly name = $derived(this.table.trim());
  /** Three parts, none empty: a job has no catalog or schema of its own to find a shorter name in. */
  readonly complete = $derived.by(() => {
    if (!this.needsTable) return true;
    const parts = nameParts(this.name);
    return parts.length === 3 && parts.every((p) => p.trim() !== "");
  });

  /** What the job runs, and the table to look up before it is made. */
  sent(): { statements: string[]; table: string | undefined } {
    const statements = scheduledStatements(this.#sql(), this.rows, qualified(...nameParts(this.name)));
    return { statements, table: this.needsTable ? this.name : undefined };
  }
}

/** Fails with `NoSuchTable` when the table is not there: the first run would find it out too late. */
export async function tableIsThere(client: QueryClient, ws: string, table: string | undefined): Promise<void> {
  if (table === undefined) return;
  await client.fetchQuery({ ...lookupQuery(ws, table, "table"), retry: false }).catch((e: unknown) => {
    throw e instanceof ApiError && e.status === 404 ? new NoSuchTable() : e;
  });
}
