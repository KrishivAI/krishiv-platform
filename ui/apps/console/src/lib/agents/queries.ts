// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's agents: the reads, and the events the pages watch.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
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

export const ownerName = (a: Agent): string => a.owner.name || a.owner.id;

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
