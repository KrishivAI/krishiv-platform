// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The sample data: the operation that installs it, read until it ends, and the query to try on it.
import { api, ApiError, body } from "./api/client";
import type { components } from "./api/schema.gen";
import { frameKeys as keys } from "./frame-query";

/** A first query on the sample data, for the SQL editor. */
export const SAMPLE_QUERY =
  "SELECT l_returnflag, l_linestatus, count(*) AS line_items, round(sum(l_extendedprice), 2) AS revenue\n" +
  "FROM samples.tpch.lineitem\nGROUP BY 1, 2\nORDER BY 1, 2";

export type Operation = components["schemas"]["Operation"];

const ENDED: ReadonlySet<string> = new Set(["succeeded", "failed", "cancelled"]);

/** An operation the console started, read every 2 s until it ends; off until `started` is there. */
export const operationQuery = (ws: string, started: Operation | undefined) => ({
  queryKey: keys.operation(ws, started?.id ?? ""),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/operations/{op}", { params: { path: { ws, op: started?.id ?? "" } } })),
  enabled: started !== undefined,
  refetchInterval: (query: { state: { data?: Operation; status: string } }) =>
    query.state.status === "error" || ENDED.has(query.state.data?.state ?? "") ? false : 2_000,
});

export type SampleInstallState = "absent" | "installing" | "installed" | "present" | "failed" | "unknown";

/** Where an install of the sample is, from its request and its operation; `unknown` when that cannot be read. */
export function sampleInstallState(
  install: { isPending: boolean; error: unknown; data?: Operation },
  operation: { isError: boolean; data?: Operation },
): SampleInstallState {
  if (install.isPending) return "installing";
  if (install.error) {
    // "already installed" has no class; a catalog of the person's own in the way has one.
    const e = install.error;
    return e instanceof ApiError && e.status === 409 && e.errorClass !== "KRISHIV_SAMPLE_CATALOG_TAKEN"
      ? "present"
      : "failed";
  }
  if (!install.data) return "absent";
  const state = operation.data?.state ?? install.data.state;
  if (state === "succeeded") return "installed";
  if (ENDED.has(state)) return "failed";
  // The install may still run: only its operation could not be read.
  return operation.isError ? "unknown" : "installing";
}
