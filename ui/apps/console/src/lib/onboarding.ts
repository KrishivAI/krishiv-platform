// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The "Set up with your agent" page's reads and rules (AO1-7): the caller's steps, each computed by the server
// from its records (no call here marks one), whether Home sends a first-run person to the page, and the MCP
// commands to copy, built from the console's own origin.
import { api, ApiError, body } from "./api/client";
import type { components } from "./api/schema.gen";
import { frameKeys as keys } from "./frame-query";

export type Onboarding = components["schemas"]["Onboarding"];
export type StepName = components["schemas"]["OnboardingStep"]["step"];

/** `GET /api/v1/w/{ws}/onboarding`; re-read on `onboarding.changed` (subject `onboarding`) and while a sample installs. */
export const onboardingQuery = (ws: string) => ({
  queryKey: keys.onboarding(ws),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/onboarding", { params: { path: { ws } } })),
  refetchInterval: (query: { state: { data?: Onboarding } }) =>
    query.state.data?.sample.state === "installing" ? 2_000 : false,
});

/** The topic the page watches; its events carry the body above, so the read is invalidated, not merged. */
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
 * (404) or a failed read sends no one anywhere; Home stays Home.
 */
export function wantsSetupPage(state: Onboarding | undefined): boolean {
  return state !== undefined && !state.dismissed && !finished(state);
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

/** section 2 step 5's commands, filled with this install's address; nothing in them is a secret (R1: OAuth in the browser). */
export function agentCommands(address: string): AgentCommand[] {
  return [
    { agent: "claude", text: `claude mcp add --transport http krishiv ${address}` },
    { agent: "codex", text: `codex mcp add krishiv --url ${address}\ncodex mcp login krishiv` },
    { agent: "cursor", text: JSON.stringify({ mcpServers: { krishiv: { url: address } } }) },
  ];
}

/** The line the person pastes into their agent. */
export const AGENT_PROMPT = "Set up Krishiv with me: https://krishiv.ai/new";

/** section 2 step 7's sample query, for the SQL editor when the person has no agent. */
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
