// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  agentCommands,
  currentStep,
  finished,
  knownSteps,
  mcpAddress,
  type Onboarding,
  shellSafe,
  type StepName,
  wantsSetupPage,
} from "./onboarding";
import { forgetSetupRedirects, takeSetupRedirect } from "./prefs";

const NAMES: StepName[] = ["installed", "organization", "mcp_connected", "data_connected", "first_query"];

function state(done: number, dismissed = false): Onboarding {
  return {
    workspace_id: "w-1",
    steps: NAMES.map((step, i) => ({
      step,
      done: i < done,
      at: i < done ? "2026-12-02T10:00:00Z" : null,
      from: "test",
    })),
    sample: { state: "absent", operation: null },
    dismissed,
  };
}

describe("onboarding rules", () => {
  it("is finished only when every step is done", () => {
    expect(finished(state(5))).toBe(true);
    expect(finished(state(4))).toBe(false);
    expect(finished({ ...state(0), steps: [] })).toBe(false);
  });

  it("sends a first-run person to the page, not one who hid it or finished, nor on a failed read", () => {
    expect(wantsSetupPage(state(2))).toBe(true);
    expect(wantsSetupPage(state(2, true))).toBe(false);
    expect(wantsSetupPage(state(5))).toBe(false);
    expect(wantsSetupPage(undefined)).toBe(false);
    expect(wantsSetupPage({ ...state(0), steps: [] })).toBe(false);
  });

  it("marks the first step not done as current", () => {
    expect(currentStep(state(2))).toBe("mcp_connected");
    expect(currentStep(state(5))).toBeUndefined();
  });

  it("builds the MCP address from the console's origin, the workspace name escaped", () => {
    expect(mcpAddress("http://localhost:8470", "default")).toBe("http://localhost:8470/w/default/mcp");
    expect(mcpAddress("https://k.example.com", "a b")).toBe("https://k.example.com/w/a%20b/mcp");
  });

  it("fills step 5's commands with the address and puts no secret in them", () => {
    const address = "http://localhost:8470/w/default/mcp";
    const [claude, codex, cursor] = agentCommands(address);
    expect(claude?.text).toBe(`claude mcp add --transport http krishiv ${address}`);
    expect(codex?.text).toBe(`codex mcp add krishiv --url ${address}\ncodex mcp login krishiv`);
    expect(JSON.parse(cursor?.text ?? "")).toEqual({ mcpServers: { krishiv: { url: address } } });
  });

  it("gives no shell command for an address a shell would not take as one word", () => {
    expect(shellSafe(mcpAddress("https://k.example.com:8470", "a b"))).toBe(true);
    for (const name of ["a'b", "a(b)", "a*", "a!b", "$(id)", "a;b", "a&b"]) {
      const address = mcpAddress("https://k.example.com", name);
      const agents = agentCommands(address).map((c) => c.agent);
      // What encodeURIComponent escapes is safe; what it leaves raw is not.
      expect(agents, name).toEqual(/[!'()*]/.test(address) ? ["cursor"] : ["claude", "codex", "cursor"]);
    }
    expect(agentCommands(mcpAddress("http://[::1]:8470", "default")).map((c) => c.agent)).toEqual(["cursor"]);
  });
});

describe("takeSetupRedirect", () => {
  it("is true once per workspace", () => {
    expect(takeSetupRedirect("once-a")).toBe(true);
    expect(takeSetupRedirect("once-a")).toBe(false);
    expect(takeSetupRedirect("once-b")).toBe(true);
    expect(takeSetupRedirect("once-a")).toBe(false);
  });

  describe("with storage off", () => {
    afterEach(() => vi.unstubAllGlobals());

    it("still answers true only once per page load, so Home does not loop back", () => {
      const off = () => {
        throw new DOMException("storage off", "SecurityError");
      };
      vi.stubGlobal("localStorage", { getItem: off, setItem: off, removeItem: off });
      expect(takeSetupRedirect("off-a")).toBe(true);
      expect(takeSetupRedirect("off-a")).toBe(false);
      expect(takeSetupRedirect("off-a")).toBe(false);
    });
  });

  it("forgets every workspace on sign-out, for the next person in the tab", () => {
    expect(takeSetupRedirect("out-a")).toBe(true);
    expect(takeSetupRedirect("out-a")).toBe(false);
    forgetSetupRedirects();
    expect(takeSetupRedirect("out-a")).toBe(true);
  });
});

describe("knownSteps", () => {
  it("skips a step this console does not know, in the list, the count and the rules", () => {
    const withUnknown = (done: number): Onboarding => {
      const s = state(done);
      return { ...s, steps: [...s.steps, { step: "future_step" as StepName, done: false, at: null, from: "test" }] };
    };
    expect(knownSteps(withUnknown(2)).map((x) => x.step)).toEqual(NAMES);
    expect(finished(withUnknown(5))).toBe(true);
    expect(currentStep(withUnknown(5))).toBeUndefined();
    expect(wantsSetupPage(withUnknown(5))).toBe(false);
  });
});
