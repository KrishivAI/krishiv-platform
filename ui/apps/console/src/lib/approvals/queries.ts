// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Approvals pages' calls. The list has no filter in the API, so the page sorts what it reads into its lists.
import { api, body } from "#lib/api/client.ts";
import type { Proposal } from "./model.ts";

const PAGE = 100;

/** The changes that move a proposal's state, for the frame's poll. It reads everything about proposals again at every
 * turn, so a new one shows too, though filing one is recorded under another name. */
export const PROPOSAL_EVENTS = [
  "proposal.accept",
  "proposal.apply",
  "proposal.reject",
  "proposal.withdraw",
  "proposal.expire",
] as const;

export const proposalsKey = (ws: string) => ["w", ws, "proposal"] as const;

export const proposalsQuery = (ws: string) => ({
  queryKey: [...proposalsKey(ws), "list"] as const,
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/proposals", {
        params: { path: { ws }, query: { page_size: PAGE, page_token: pageParam } },
      }),
    ),
});

/** How many proposals wait for an answer: open and not past their time, as far as the first page goes. */
export const waitingQuery = (ws: string) => ({
  queryKey: [...proposalsKey(ws), "waiting"] as const,
  queryFn: async () => {
    const { items } = body(
      await api.GET("/api/v1/w/{ws}/proposals", { params: { path: { ws }, query: { page_size: PAGE } } }),
    );
    const now = Date.now();
    return items.filter((p) => p.state === "open" && Date.parse(p.expires_at) > now).length;
  },
});

export const proposalQuery = (ws: string, proposal: string) => ({
  queryKey: [...proposalsKey(ws), "one", proposal] as const,
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/proposals/{proposal}", { params: { path: { ws, proposal } } })),
});

/** Runs the proposed change as the person who asks; the answer says whether it was made (`applied`) or refused. */
export async function accept(ws: string, proposal: string): Promise<Proposal> {
  return body(await api.POST("/api/v1/w/{ws}/proposals/{proposal}:accept", { params: { path: { ws, proposal } } }));
}

export async function reject(ws: string, proposal: string): Promise<Proposal> {
  return body(await api.POST("/api/v1/w/{ws}/proposals/{proposal}:reject", { params: { path: { ws, proposal } } }));
}
