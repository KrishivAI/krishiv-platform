// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's agents and their credentials, for the API stub: one with a credential, one that an admin
// suspended and whose owner is a team, and one with two credentials, as many as an agent can have.
import type { Request } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";

type Agent = components["schemas"]["Agent"];
type Credential = components["schemas"]["AgentCredential"];

const LIST = "/api/v1/org/agents";
export const SALES = "sp_01jde6x3rgf8xsrbaebxn7q5aa";
export const TRIAGE = "sp_01jde6x3rgf8xsrbaebxn7q5ab";
export const LOADER = "sp_01jde6x3rgf8xsrbaebxn7q5ac";
export const MADE = "sp_01jde6x3rgf8xsrbaebxn7q5az";
const NOW = "2026-11-28T17:41:00Z";

export const AGENTS: Agent[] = [
  {
    id: LOADER,
    name: "loader",
    owner: { kind: "team", id: "team_01jde6x3rgf8xsrbaebxn7q36b", name: "data-eng" },
    purpose: "Loads the partner files every night",
    state: "active",
    created_at: "2026-11-02T08:00:00Z",
    version: 1,
  },
  {
    id: SALES,
    name: "sales-helper",
    owner: { kind: "person", id: "usr_01jde6x3rgf8xsrbaebxn7q35d", name: "Priya Shah" },
    purpose: "Answers the sales team's questions about orders",
    software: "LangGraph 1.2",
    state: "active",
    created_at: "2026-11-12T09:30:00Z",
    version: 3,
  },
  {
    id: TRIAGE,
    name: "ticket-triage",
    owner: { kind: "team", id: "team_01jde6x3rgf8xsrbaebxn7q36c", name: "analytics" },
    purpose: "Sorts support tickets by product",
    state: "suspended",
    suspended_as: "org_admin",
    suspension_reason: "Reads far more tables than it needs",
    created_at: "2026-11-20T14:00:00Z",
    version: 5,
  },
];

const credential = (end: string, more: Partial<Credential> = {}): Credential => ({
  id: `agc_01jde6x3rgf8xsrbaebxn7q6${end}`,
  client_id: `agc_01jde6x3rgf8xsrbaebxn7q6${end}`,
  created_at: "2026-11-12T09:31:00Z",
  expires_at: "2027-02-10T09:31:00Z",
  ...more,
});
export const CREDENTIALS: Record<string, Credential[]> = {
  [SALES]: [credential("aa", { last_used_at: "2026-11-28T16:05:00Z" })],
  [TRIAGE]: [],
  [LOADER]: [credential("b1"), credential("b2", { created_at: "2026-11-26T10:00:00Z" })],
};
/** The secret of a credential made in the stub: a fixed text, no real one. */
export const MADE_SECRET = "stub-secret-shown-once";

/** Whether a DELETE is one of an agent or of a credential: the server answers 204. */
export const isAgentDelete = (path: string): boolean =>
  /^\/api\/v1\/org\/agents\/[^/]+(\/credentials\/[^/]+)?$/.test(path);

/** Whether a POST makes an agent or a credential: the server answers 201. */
export const isAgentMade = (path: string): boolean =>
  path === LIST || /^\/api\/v1\/org\/agents\/[^/]+\/credentials$/.test(path);

/** The answer to an agents call; undefined when the path is none. */
export function agentAnswer(method: string, path: string, request: Request): unknown {
  if (path === LIST) {
    if (method === "GET") return { items: AGENTS, next_page_token: null };
    if (method !== "POST") return undefined;
    const sent = request.postDataJSON() as { name: string; purpose: string; software?: string; owner: Agent["owner"] };
    return { ...sent, id: MADE, state: "active", created_at: NOW, version: 1 };
  }
  // A new agent becomes a member of a workspace: it can only be a Viewer.
  if (method === "POST" && /^\/api\/v1\/w\/[^/]+\/agents$/.test(path)) return { roles: ["viewer"] };
  const match = /^\/api\/v1\/org\/agents\/([^/:]+)(\/credentials|:transfer|:suspend|:resume)?$/.exec(path);
  const agent = match && AGENTS.find((a) => a.id === match[1]);
  if (!agent) return undefined;
  const next = { ...agent, version: agent.version + 1 };
  const body = method === "GET" ? {} : ((request.postDataJSON() ?? {}) as Record<string, never>);
  switch (`${method} ${match[2] ?? ""}`) {
    case "GET ":
      return agent;
    case "PATCH ":
      return { ...next, ...body };
    case "GET /credentials":
      return { items: CREDENTIALS[agent.id], next_page_token: null };
    case "POST /credentials":
      return { ...credential("zz", { created_at: NOW }), ...body, client_secret: MADE_SECRET };
    case "POST :transfer":
      return { ...next, owner: { kind: "team", name: "data-eng", ...(body["owner"] as object | undefined) } };
    case "POST :suspend":
      return { ...next, state: "suspended", suspended_as: "org_admin", suspension_reason: body["reason"] };
    case "POST :resume":
      return { ...next, state: "active", suspended_as: undefined, suspension_reason: undefined };
    default:
      return undefined;
  }
}
