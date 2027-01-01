// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Compute, ComputeSize } from "./model.ts";
import { computeLine, failedAtStart, idleText, sizeShort, sizeText, tone, users, whyText } from "./rows.ts";
import { waitText } from "./wait.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
type Line = Parameters<typeof computeLine>[0];
const compute = (over: Partial<Line>): Line => ({ state: "running", ...over }) as Line;
const failure = (reason: string) =>
  ({ reason, message: "said by the server", at: "2026-11-28T17:30:00Z" }) as NonNullable<Compute["last_failure"]>;
const line = (over: Partial<Line>) => computeLine(compute(over), NOW, "en-GB");

describe("computeLine", () => {
  it("counts what runs and what waits", () => {
    expect(line({})).toBe("Running");
    expect(line({ running_queries: 1 })).toBe("Running, 1 query now");
    expect(line({ running_queries: 3, queued_queries: 2 })).toBe("Running, 3 queries now, 2 wait");
    expect(line({ queued_queries: 1 })).toBe("Running, 1 waits");
  });
  it("tells a start that failed from a compute that ended", () => {
    expect(line({ state: "failed", last_failure: failure("quota") })).toMatch(/^Did not start /);
    expect(line({ state: "failed", last_failure: failure("crashed") })).toMatch(/^Failed /);
    expect(line({ state: "failed" })).toBe("Failed");
  });
  it("says why it is stopped, unless a person stopped it", () => {
    expect(line({ state: "stopped", start_refusal: "stopped_by_user" })).toBe("Stopped");
    expect(line({ state: "stopped" })).toBe("Stopped");
  });
});

describe("waitText", () => {
  const waits = (reason: string, message = "said by the server") => ({
    reason,
    message,
    since: "2026-11-28T17:30:00Z",
  });
  it("says what a start waits for, and what helps when the server is full", () => {
    const full = waits("backend_unavailable", "backend unavailable: port_range_exhausted");
    expect(line({ state: "starting", start_waiting: full })).toBe(
      "Starting. This server already runs as many computes as it can. Stop another one.",
    );
    expect(line({ state: "starting" })).toBe("Starting");
    const said = ["backend_unavailable", "local_user_freeing", "a new word"].map((reason) => waitText(waits(reason)));
    expect(new Set([...said, waitText(full)]).size).toBe(4);
  });
  it("says nothing of a start once the compute runs", () => {
    expect(line({ state: "running", start_waiting: waits("backend_unavailable") })).toBe("Running");
  });
});

describe("whyText", () => {
  it("has a sentence for every known reason, and one for the others", () => {
    const known = [
      "start_failed",
      "start_timeout",
      "crashed",
      "quota",
      "queue_eviction",
      "local_users_exhausted",
      "KRISHIV_ROUTER_CERT_UNAVAILABLE",
    ];
    const said = known.map(whyText);
    expect(new Set(said).size).toBe(known.length);
    expect(said).not.toContain(whyText("anything else"));
    expect(whyText(undefined)).toBe(whyText("anything else"));
    expect(known.filter((reason) => !failedAtStart({ last_failure: failure(reason) }))).toEqual(["crashed"]);
  });
});

it("tone: red for what is down, amber for what comes back by itself", () => {
  expect((["failed", "unreachable", "failed_restarting", "running", "stopped"] as const).map(tone)).toEqual([
    "err",
    "err",
    "warn",
    undefined,
    undefined,
  ]);
});

describe("sizes", () => {
  const sizes = [
    { name: "XS", cpu: 1, memory_bytes: 1.5 * 1024 ** 3, available: true },
    { name: "S", cpu: 8, memory_bytes: 32 * 1024 ** 3, available: true },
  ] as ComputeSize[];
  it("names the cores and the memory", () => {
    expect(sizeText("S", sizes, "en")).toBe("S, 8 cores and 32 GB");
    expect(sizeText("XS", sizes, "en")).toBe("XS, 1 core and 1.5 GB");
    expect(sizeShort(sizes[1]!, "en")).toBe("8 cores, 32 GB");
  });
  it("keeps the bare name of a size that is gone", () => {
    expect(sizeText("L", sizes, "en")).toBe("L");
    expect(sizeText("L", undefined, "en")).toBe("L");
  });
});

it("idleText", () => {
  expect([900, 3600, null].map(idleText)).toEqual(["15 minutes", "1 hour", "Never"]);
});

it("users: the owner first, then everyone with a right to use it, once each", () => {
  const asha = { id: "usr_1", kind: "user", name: "Asha Rao" };
  const team = { id: "grp_1", kind: "group", name: "analysts" };
  const noName = { id: "usr_9", kind: "user", name: "" };
  const grant = (grantee: object, verb: string) => ({ grantee, verb });
  const of = {
    owner: asha,
    items: [
      grant(team, "USE"),
      grant(asha, "MANAGE"),
      grant(noName, "use"),
      grant({ ...team, name: "guests" }, "SELECT"),
    ],
  } as unknown as Parameters<typeof users>[0];
  expect(users(of)).toEqual(["Asha Rao", "analysts", "usr_9"]);
  expect(users({ items: [] })).toEqual([]);
});
