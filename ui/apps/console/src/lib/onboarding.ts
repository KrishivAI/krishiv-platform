// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The "Set up with your agent" page's reads and rules (AO1-P): the caller's steps, each computed by the server
// from its records (no call here marks one), whether Home sends a first-run person to the page, and the MCP
// commands to copy, built from the console's own origin.
import { api, body } from "./api/client";
import type { components } from "./api/schema.gen";

export type Onboarding = components["schemas"]["Onboarding"];
export type StepName = components["schemas"]["OnboardingStep"]["step"];

/** The read's key, here and not with the frame's keys: only Home and the setup page load it. */
export const onboardingKey = (ws: string) => ["w", ws, "onboarding"] as const;

/** `GET /api/v1/w/{ws}/onboarding`; re-read as a watched topic (every 30 s) and, while a sample installs, every 2 s. */
export const onboardingQuery = (ws: string) => ({
  queryKey: onboardingKey(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/onboarding", { params: { path: { ws } } })),
  refetchInterval: (query: { state: { data?: Onboarding } }) =>
    query.state.data?.sample.state === "installing" ? 2_000 : false,
});

/** The topic the page watches: the server has no event stream, so `live.svelte.ts` re-reads it on its interval. */
export const ONBOARDING_TOPIC = "onboarding.changed";

const KNOWN: ReadonlySet<string> = new Set<StepName>([
  "installed",
  "organization",
  "mcp_connected",
  "data_connected",
  "first_query",
]);

/** The steps this console has text for, in the server's order; a step a newer server adds is skipped, not fatal. */
export function knownSteps(state: Onboarding): Onboarding["steps"] {
  return state.steps.filter((s) => KNOWN.has(s.step));
}

/** Every known step done: nothing left to set up. */
export function finished(state: Onboarding): boolean {
  const steps = knownSteps(state);
  return steps.length > 0 && steps.every((s) => s.done);
}

/**
 * Home sends the person to the page on a first run: steps left, the page not hidden. A server without the route
 * (404), a failed read or a list with no step this console knows sends no one anywhere; Home stays Home.
 */
export function wantsSetupPage(state: Onboarding | undefined): boolean {
  return state !== undefined && !state.dismissed && currentStep(state) !== undefined;
}

/** The step the page marks as current: the first one not done, if any. */
export function currentStep(state: Onboarding): StepName | undefined {
  return knownSteps(state).find((s) => !s.done)?.step;
}

/** The install's MCP address for `ws`, from the console's origin. */
export function mcpAddress(origin: string, ws: string): string {
  return new URL(`/w/${encodeURIComponent(ws)}/mcp`, origin).href;
}

export type AgentCommand = { agent: "claude" | "codex" | "cursor"; text: string };

/**
 * True for an address a shell takes as one plain word. `encodeURIComponent` leaves `! ' ( ) *` as they are, and an IPv6
 * host has brackets: the setup tool (`krishiv-platform-mcp`, `setup.rs`) gives no command for such an address either.
 */
export function shellSafe(address: string): boolean {
  return /^[A-Za-z0-9:/._~%-]+$/.test(address);
}

/**
 * The commands for the agents the page names, filled with this install's address; nothing in them is a secret (the
 * agent signs in through the browser). An address that is not `shellSafe` gets only the entry that no shell reads.
 */
export function agentCommands(address: string): AgentCommand[] {
  const cursor: AgentCommand = {
    agent: "cursor",
    text: JSON.stringify({ mcpServers: { krishiv: { url: address } } }),
  };
  if (!shellSafe(address)) return [cursor];
  return [
    { agent: "claude", text: `claude mcp add --transport http krishiv ${address}` },
    { agent: "codex", text: `codex mcp add krishiv --url ${address}\ncodex mcp login krishiv` },
    cursor,
  ];
}

/** The line the person pastes into their agent. */
export const AGENT_PROMPT = "Set up Krishiv with me: https://krishiv.ai/new";
