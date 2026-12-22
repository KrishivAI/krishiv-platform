// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The compute policies of a workspace: the list, page by page, the computes outside their policy, and the three writes.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { Limits, Policy } from "./model.ts";

/** Everything the page reads: a write can change both the list and which computes are outside their policy. */
export const policiesKey = (ws: string) => ["w", ws, "compute-policies"] as const;

export const policiesQuery = (ws: string) => ({
  queryKey: [...policiesKey(ws), "list"] as const,
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/compute-policies", {
        params: { path: { ws }, query: { page_size: 100, page_token: pageParam } },
      }),
    ),
});

export const complianceQuery = (ws: string) => ({
  queryKey: [...policiesKey(ws), "compliance"] as const,
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/compute-policies/compliance", { params: { path: { ws } } })).items,
});

export async function createPolicy(ws: string, subject: string, limits: Limits): Promise<Policy> {
  return body(
    await api.POST("/api/v1/w/{ws}/compute-policies", { params: { path: { ws } }, body: { subject, ...limits } }),
  );
}

type At = Pick<Policy, "id" | "version">;

export async function changePolicy(ws: string, p: At, limits: Limits): Promise<Policy> {
  return body(
    await api.PATCH("/api/v1/w/{ws}/compute-policies/{policy}", {
      params: { path: { ws, policy: p.id }, header: ifMatch(p.version) },
      body: limits,
    }),
  );
}

export async function deletePolicy(ws: string, p: At): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/compute-policies/{policy}", {
    params: { path: { ws, policy: p.id }, header: ifMatch(p.version) },
  });
}
