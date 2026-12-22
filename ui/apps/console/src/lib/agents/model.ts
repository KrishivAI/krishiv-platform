// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's agents: the list's filter, the limits of what is typed, what a refusal means, the reads and
// the events the pages watch.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/agents.ts";
import { keys } from "#lib/query.ts";

export type Agent = components["schemas"]["Agent"];
export type AgentCredential = components["schemas"]["AgentCredential"];
export type NewCredential = components["schemas"]["NewCredential"];
export type AgentOwner = components["schemas"]["AgentOwner"];

/** The audit actions that change an agent, or the name of the person or team that answers for it. */
export const AGENT_EVENTS = [
  "agent.create",
  "agent.update",
  "agent.delete",
  "agent.transfer",
  "agent.suspend",
  "agent.resume",
  "person.update",
  "team.update",
] as const;
export const AGENT_CREDENTIAL_EVENTS = ["agent_credential.create", "agent_credential.delete"] as const;

/** The server's limits, in characters. */
export const NAME_MAX = 255;
export const PURPOSE_MAX = 500;
export const SOFTWARE_MAX = 200;
export const REASON_MAX = 500;
/** Live credentials an agent can have: one in use, and the one that replaces it. */
export const CREDENTIALS_MAX = 2;

export const STATES = ["all", "active", "suspended"] as const;
export type StateFilter = (typeof STATES)[number];

export const ownerName = (a: Agent): string => a.owner.name || a.owner.id;

/** The agents in a state whose name, purpose or owner holds the search text (any case, spaces at the ends ignored). */
export function filterAgents(all: readonly Agent[], search: string, state: StateFilter): Agent[] {
  const q = search.trim().toLocaleLowerCase();
  return all.filter(
    (a) =>
      (state === "all" || a.state === state) &&
      (q === "" || [a.name, a.purpose, ownerName(a)].some((s) => s.toLocaleLowerCase().includes(q))),
  );
}

/** Why a line of text cannot be sent, or `undefined`. The server trims it and counts characters, not code units. */
export function textProblem(value: string, max: number, missing?: string): string | undefined {
  const text = value.trim();
  if (text === "") return missing;
  if (/\p{Cc}/u.test(text)) return m.oneLine();
  return [...text].length > max ? m.tooLong({ count: max }) : undefined;
}

export const nameProblem = (name: string) => textProblem(name, NAME_MAX, m.nameRequired());
export const purposeProblem = (purpose: string) => textProblem(purpose, PURPOSE_MAX, m.purposeRequired());
export const softwareProblem = (software: string) => textProblem(software, SOFTWARE_MAX);
export const reasonProblem = (reason: string) => textProblem(reason, REASON_MAX);

/** The choice of an owner field, `person:<id>` or `team:<id>`, as the API takes it; `undefined` when none is made. */
export function ownerOf(choice: string): AgentOwner | undefined {
  const at = choice.indexOf(":");
  const kind = choice.slice(0, at);
  const id = choice.slice(at + 1);
  return (kind === "person" || kind === "team") && id !== "" ? { kind, id } : undefined;
}

export const isNameTaken = (error: unknown): boolean =>
  error instanceof ApiError && error.errorClass === "KRISHIV_AGENT_NAME_TAKEN";

/** A failed request in words: what to do about the refusals that have a next step, else the server's own message. */
export function refusalText(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.errorClass === "KRISHIV_AGENT_CREDENTIAL_LIMIT") return m.credentialLimit({ count: CREDENTIALS_MAX });
    if (error.errorClass === "KRISHIV_AGENT_NO_OWNER") return m.noOwner();
  }
  return error instanceof Error ? error.message : String(error);
}

/** A state this page does not know yet is shown as the server wrote it. */
export function stateWord(state: string): string {
  if (state === "active") return m.stateActive();
  return state === "suspended" ? m.stateSuspended() : state;
}

export const stateTone = (state: string): "ok" | "warn" | "nodot" =>
  state === "active" ? "ok" : state === "suspended" ? "warn" : "nodot";

export const agentsQuery = () => ({
  queryKey: keys.agents(),
  // Every page: the search needs the whole list.
  queryFn: async () => {
    const items: Agent[] = [];
    let page_token: string | undefined;
    do {
      const page = body(await api.GET("/api/v1/org/agents", { params: { query: { page_size: 1000, page_token } } }));
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** One agent, with the `version` a change or delete is based on. */
export const agentQuery = (id: string) => ({
  queryKey: keys.agent(id),
  queryFn: async () => body(await api.GET("/api/v1/org/agents/{agent}", { params: { path: { agent: id } } })),
});

/** An agent's live credentials, oldest first: two at most, so one page holds them. */
export const agentCredentialsQuery = (id: string) => ({
  queryKey: keys.agentCredentials(id),
  queryFn: async () =>
    body(await api.GET("/api/v1/org/agents/{agent}/credentials", { params: { path: { agent: id } } })).items,
});
