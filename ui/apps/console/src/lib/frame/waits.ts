// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What waits for an answer, for the number at the menu's Requests entry. Every page loads the menu, so the reads
// themselves come after it (`waits-read.ts`).
const reads = () => import("./waits-read.ts");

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

/** How many proposals wait for an answer: open and not past their time, as far as the first page goes. */
export const waitingQuery = (ws: string) => ({
  queryKey: [...proposalsKey(ws), "waiting"] as const,
  queryFn: async () => (await reads()).proposalsWaiting(ws),
});

/** The changes of a request, for `Live.watch`. */
export const REQUEST_EVENTS = ["access_request.create", "access_request.approve", "access_request.decline"] as const;

/** `access_request` is the subject type of `access_request.*`, so an event reads the list again. */
export const requestsKey = (ws: string) => ["w", ws, "access_request", "list"] as const;

/** The access requests that wait for this person. Under the list's key, so what reads that again reads this again. */
export const requestsWaitingQuery = (ws: string, me: string) => ({
  queryKey: [...requestsKey(ws), "waiting"] as const,
  queryFn: async () => (await reads()).requestsWaiting(ws, me),
});
