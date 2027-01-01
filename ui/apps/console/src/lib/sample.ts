// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sample data: the operation that installs it, read until it ends, and the query to try on it.
import { api, ApiError, body } from "./api/client";
import type { components } from "./api/schema.gen";
import { frameKeys as keys } from "./frame-query";
import type { Capabilities } from "./session";

/** A first query on the sample data, for the SQL editor. */
export const SAMPLE_QUERY =
  "SELECT l_returnflag, l_linestatus, count(*) AS line_items, round(sum(l_extendedprice), 2) AS revenue\n" +
  "FROM samples.tpch.lineitem\nGROUP BY 1, 2\nORDER BY 1, 2";

/** Whether the caller may load the sample data, which makes a catalog. Only a report that says no hides the button. */
export const sampleRefused = (caps: Capabilities | undefined): boolean => caps?.refused.includes("catalog") ?? false;

export type Operation = components["schemas"]["Operation"];

const ENDED: ReadonlySet<string> = new Set(["succeeded", "failed", "cancelled"]);
/** Over: in a state that ends an operation, or, in a state this console does not know, with its end time set. */
const ended = (op: Operation | undefined): boolean =>
  op !== undefined && (ENDED.has(op.state) || Boolean(op.finished_at));

/** An operation the console started, read every 2 s until it ends; off until `started` is there. */
export const operationQuery = (ws: string, started: Operation | undefined) => ({
  queryKey: keys.operation(ws, started?.id ?? ""),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/operations/{op}", { params: { path: { ws, op: started?.id ?? "" } } })),
  enabled: started !== undefined,
  refetchInterval: (query: { state: { data?: Operation; status: string } }) =>
    query.state.status === "error" || ended(query.state.data) ? false : 2_000,
});

/**
 * Whether the sample data is loaded. The name is looked up only where a managed catalog `samples` is listed: without
 * one the answer is known, and a lookup that ends in 404 would stand in the browser's console on every visit.
 * `lineitem` is the last table an install makes.
 */
export const sampleLoadedQuery = (ws: string) => ({
  queryKey: keys.sampleLoaded(ws),
  queryFn: async (): Promise<boolean> => {
    const path = { ws };
    const list = body(await api.GET("/api/v1/w/{ws}/catalogs", { params: { path, query: { page_size: "100" } } }));
    if (!list.next_page_token && !list.items.some((c) => c.name === "samples" && c.kind === "managed")) return false;
    try {
      const query = { name: "samples.tpch.lineitem", kind: "table" };
      body(await api.GET("/api/v1/w/{ws}/lookup", { params: { path, query } }));
      return true;
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return false;
      throw e;
    }
  },
  staleTime: 0,
});

export type SampleInstallState = "checking" | "absent" | "installing" | "installed" | "present" | "failed" | "unknown";

/**
 * Where an install of the sample is, from its request and its operation; `unknown` when that cannot be read. Before
 * one is started, `loaded` says whether the data is there; when that cannot be read, the install is offered.
 */
export function sampleInstallState(
  install: { isPending: boolean; error: unknown; data?: Operation },
  operation: { isError: boolean; data?: Operation },
  loaded: { isPending: boolean; data?: boolean },
): SampleInstallState {
  if (install.isPending) return "installing";
  if (install.error) {
    // "already installed" has no class; a catalog of the person's own in the way has one.
    const e = install.error;
    return e instanceof ApiError && e.status === 409 && e.errorClass !== "KRISHIV_SAMPLE_CATALOG_TAKEN"
      ? "present"
      : "failed";
  }
  if (!install.data) return loaded.isPending ? "checking" : loaded.data ? "present" : "absent";
  const op = operation.data ?? install.data;
  if (op.state === "succeeded") return "installed";
  if (ENDED.has(op.state)) return "failed";
  // It ended in a state not known here, or it may still run and only its operation could not be read.
  return ended(op) || operation.isError ? "unknown" : "installing";
}
