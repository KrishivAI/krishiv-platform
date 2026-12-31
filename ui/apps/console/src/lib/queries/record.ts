// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A query's record as the Query page and the SQL editor's Plan tab read it (GetQuery shape), made from the served
// `GET …/queries/{query_id}`. The served record holds the outcome and the numbers, and the error's message for the
// person who ran the query only. The plan, the profile and the advisor's line are the engine's (`GetQuery`) and no
// route serves them yet, so they are null here and the Query page leaves them out. No messages: the SQL editor imports
// this module, which must not pull the Queries pages' messages into its chunk.
import { api, body } from "#lib/api/client.ts";
import { publicId } from "#lib/api/public-id.ts";
import type { components } from "#lib/api/schema.gen.ts";
import type { QuerySource } from "./model.ts";

export type QueryRecord = components["schemas"]["QueryRecord"];
export type QueryError = components["schemas"]["QueryError"];
export type OperatorTime = components["schemas"]["OperatorTime"];
export type PlanNode = components["schemas"]["PlanNode"];

/** The page's view of one query. */
export type QueryDetail = {
  id: string;
  state: string;
  plan: PlanNode[] | null;
  plan_pending: boolean;
  title: string | null;
  text: string | null;
  /** The compute itself reported the query. */
  reported: boolean;
  /** The text is kept from the caller, who may not manage the compute that reported it. */
  text_hidden: boolean;
  person: string | null;
  person_id: string | null;
  source: QuerySource;
  source_name: string | null;
  source_link: string | null;
  query_tag: string | null;
  compute: string;
  session: string;
  compute_present: boolean;
  engine_version: string | null;
  submitted_at: string | null;
  started_at: string | null;
  ended_at: string | null;
  /** The job and its run that ran the query, for a query of a job. */
  job_id: string | null;
  job_run_id: string | null;
  queued_ms: number | null;
  wall_ms: number | null;
  cpu_ms: number | null;
  bytes_read: number | null;
  rows: number | null;
  peak_memory_bytes: number | null;
  spill_bytes: number | null;
  cost_credits: number | null;
  error: QueryError | null;
  profile: OperatorTime[] | null;
  advice: string | null;
};

const SOURCES: readonly string[] = ["sql_editor", "notebook", "job_run", "bi_tool", "agent", "other"];
const ms = (ns: number | null | undefined) => (ns == null ? null : Math.round(ns / 1_000_000));

/**
 * The compute a record ran on, of the workspace's computes: by its id, which a record may give as the stored UUID,
 * else by the name the record holds. Undefined when neither matches (the compute is gone or renamed).
 */
export function ranOn<C extends { id: string; name: string }>(
  computes: readonly C[],
  r: QueryRecord | undefined,
): C | undefined {
  if (!r) return undefined;
  const id = publicId("cmp", r.compute_id);
  return (
    computes.find((c) => c.id === id) ?? (r.compute_name ? computes.find((c) => c.name === r.compute_name) : undefined)
  );
}

/**
 * The served record as the page's view; `computeName` names the compute while it exists, and `computePresent` is
 * false once the workspace's computes are read and the record's compute is not among them.
 */
export function detailOf(r: QueryRecord, computeName?: string, computePresent = true): QueryDetail {
  return {
    id: r.query_id,
    state: r.state,
    plan: null,
    plan_pending: false,
    title: null,
    text: r.statement_text ?? null,
    reported: r.reported_by === "compute",
    text_hidden: r.statement_hidden,
    person: r.principal_name ?? r.principal_id ?? null,
    // Only a person has a page, and an engine record of one the server did not match has no name.
    person_id: r.principal_kind === "person" && r.principal_name ? (r.principal_id ?? null) : null,
    source: (SOURCES.includes(r.source) ? r.source : "other") as QuerySource,
    source_name: r.actor_name ?? null,
    source_link: null,
    query_tag: r.query_tag ?? null,
    compute: computeName ?? r.compute_name ?? r.compute_id,
    session: r.session_id,
    compute_present: computePresent,
    engine_version: null,
    submitted_at: r.submitted_at ?? null,
    started_at: r.started_at ?? null,
    ended_at: r.ended_at ?? null,
    job_id: r.job_id ?? null,
    job_run_id: r.job_run_id ?? null,
    queued_ms: ms(r.queued_ns),
    wall_ms: ms(r.wall_ns),
    cpu_ms: ms(r.cpu_ns),
    bytes_read: r.bytes_scanned ?? null,
    rows: r.rows_read ?? null,
    peak_memory_bytes: r.peak_memory_bytes ?? null,
    spill_bytes: r.spill_bytes ?? null,
    cost_credits: null,
    error: r.error_class ? { error_class: r.error_class, message: r.error_message ?? "" } : null,
    profile: null,
    advice: null,
  };
}

/** What a query's id needs beside it to name one query: the id is the engine's, unique within a session only. */
export type RanIn = { compute?: string | undefined; session?: string | undefined };

/** One query. Without the compute and the session: the running or queued one of that id, else the newest that ended. */
export async function readRecord(ws: string, id: string, { compute, session }: RanIn = {}): Promise<QueryRecord> {
  return body(
    await api.GET("/api/v1/w/{ws}/queries/{query_id}", {
      params: { path: { ws, query_id: id }, query: { ...(compute && { compute }), ...(session && { session }) } },
    }),
  );
}

/** The same two in the address of the query's page. */
export function ranInSearch({ compute, session }: RanIn): string {
  const p = new URLSearchParams();
  if (compute) p.set("compute", compute);
  if (session) p.set("session", session);
  const text = p.toString();
  return text ? `?${text}` : "";
}
