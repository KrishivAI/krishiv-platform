// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The workspace's settings for agents and MCP. The console changes one of them, the compute an agent's tools run on
// when neither the address nor the agent names one.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { keys } from "#lib/query.ts";

export type AgentSettings = components["schemas"]["AgentSettings"];
export type AgentSettingsAnswer = components["schemas"]["AgentSettingsAnswer"];

export const agentSettingsQuery = (ws: string) => ({
  queryKey: keys.agentSettings(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/settings/agents", { params: { path: { ws } } })),
});

/** What to send for another compute. The server takes the whole state, so everything else goes back as it was read. */
export function withCompute(read: AgentSettingsAnswer, compute: string): AgentSettings {
  // The answer writes some words of the settings as any text; they are ones the server itself knows.
  const state = { ...read, default_mcp_compute: compute === "" ? null : compute } as AgentSettings & {
    version?: number;
  };
  delete state.version;
  return state;
}
