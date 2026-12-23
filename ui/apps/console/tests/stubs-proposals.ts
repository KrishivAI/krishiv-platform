// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What agents proposed in `acme`, for the API stub: two that wait (a changed and a deleted context item), one that
// expired without the server having marked it, and one of each decision.
import type { components } from "../src/lib/api/schema.gen";
import { LOADER, SALES } from "./stubs-agents";

type Proposal = components["schemas"]["Proposal"];
type Payload = components["schemas"]["ProposalPayload"];

const LIST = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/proposals";
const WS = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const id = (end: string) => `prp_01jde6x3rgf8xsrbaebxn7q3${end}`;
export const WAITING_UPDATE = id("aa");
export const WAITING_DELETE = id("ab");
export const LATE = id("ac");
export const APPLIED = id("ad");
export const FAILED = id("ae");
export const REJECTED = id("af");
const ME = { kind: "person", id: "m-1" } as const;

const proposal = (end: string, more: Partial<Proposal> = {}): Proposal => ({
  id: id(end),
  proposer: { kind: "agent", id: SALES, name: "sales-helper" },
  kind: "api",
  target: "update_context_item",
  summary: "Say that orders are counted in euros",
  object_type: "workspace",
  object_id: WS,
  verb: "manage",
  state: "open",
  created_at: "2026-11-28T15:10:00Z",
  expires_at: "2026-12-05T15:10:00Z",
  ...more,
});

export const PROPOSALS: Proposal[] = [
  proposal("aa"),
  proposal("ab", {
    proposer: { kind: "agent", id: LOADER, name: "loader" },
    target: "delete_context_item",
    summary: "Fix a typo",
    created_at: "2026-11-28T11:00:00Z",
    expires_at: "2026-11-28T17:42:00Z",
  }),
  proposal("ac", { summary: "Name the new region", expires_at: "2026-11-28T17:00:00Z" }),
  proposal("ad", { summary: "Describe refunds", state: "applied", decided_by: ME }),
  proposal("ae", {
    summary: "Describe returns",
    state: "failed",
    decided_by: { kind: "person", id: "usr_01jde6x3rgf8xsrbaebxn7q35d" },
    error_class: "KRISHIV_VERSION_MISMATCH",
  }),
  proposal("af", { summary: "Drop the price rules", state: "rejected", decided_by: ME }),
];

export const PAYLOAD: Payload = {
  held: "here",
  arguments: {
    path: { ws: WS, item: "ctx_01jde6x3rgf8xsrbaebxn7q34x" },
    body: { name: "orders", document: "Order amounts are in euros.", tables: ["main.sales.orders"] },
    if_match: '"4"',
  },
};

/** What was decided through one stub, by proposal id. */
export type Decisions = Map<string, Partial<Proposal>>;

/**
 * The stub's answer for a proposals path, or `undefined` when it is none. A decision answers as decided by the caller,
 * is kept in `decisions`, and later reads show it.
 */
export function proposalAnswer(method: string, path: string, decisions: Decisions): unknown {
  const proposals = PROPOSALS.map((p) => ({ ...p, ...decisions.get(p.id) }));
  if (path === LIST) return method === "GET" ? { items: proposals, next_page_token: null } : undefined;
  const match = path.startsWith(`${LIST}/`) ? /^([^/:]+)(:accept|:reject)?$/.exec(path.slice(LIST.length + 1)) : null;
  const found = match && proposals.find((p) => p.id === match[1]);
  if (!found) return undefined;
  if (method === "GET" && !match[2]) return { ...found, payload: PAYLOAD };
  if (method !== "POST" || !match[2]) return undefined;
  decisions.set(found.id, { state: match[2] === ":accept" ? "applied" : "rejected", decided_by: ME });
  return { ...found, ...decisions.get(found.id) };
}
