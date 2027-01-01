// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Compute, ComputeSession } from "./model";
import { engineText, happened, limitTexts, pageLine, sessionLine, type ComputeEvent } from "./page-words";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const C: Compute = {
  id: "c-1",
  name: "etl-m",
  kind: "shared",
  state: "running",
  start_refusal: null,
  size: "M",
  backend: "local",
  engine_setting: "stable",
  engine_version: "0.4.0",
  idle_timeout: 900,
  limits: {},
  privileges: ["USE"],
  generation: 3,
  running_since: "2026-11-28T14:02:00Z",
};

describe("the line under the name", () => {
  it("says since when it runs and how busy it is", () => {
    const line = (v: Partial<Compute>) => pageLine({ ...C, ...v }, NOW, "en-US");
    expect(line({})).toMatch(/^Running since \d\d:02$/);
    expect(line({ running_queries: 1, queued_queries: 1 })).toMatch(/:02, 1 query runs and 1 waits$/);
    expect(line({ running_queries: 3, queued_queries: 2 })).toMatch(/:02, 3 queries run and 2 wait$/);
    expect(line({ running_queries: 0, queued_queries: 2 })).toMatch(/:02, 2 queries wait$/);
    expect(line({ state: "stopped", running_since: null })).toBe("Stopped");
  });
  it("names the day of an earlier start", () => {
    expect(pageLine({ ...C, running_since: "2026-11-25T12:02:00Z" }, NOW, "en-US")).toMatch(/Wednesday/);
  });
});

describe("the engine and the limits", () => {
  it("names the setting with the version when one is known", () => {
    expect(engineText(C)).toBe("Stable, 0.4.0");
    expect(engineText({ engine_setting: "lts", engine_version: null })).toBe("Long-term support");
    expect(engineText({ engine_setting: "0.4", engine_version: null })).toBe("One version, 0.4");
    expect(engineText({ engine_setting: "0.4", engine_version: "0.4.2" })).toBe("One version, 0.4.2");
  });
  it("says each limit, or that it is the engine's own", () => {
    expect(limitTexts({}, "en-US")).toEqual({
      concurrency: "The engine's own limit",
      memoryGib: "The engine's own limit",
      timeLimitMin: "The engine's own limit",
    });
    expect(
      limitTexts({ concurrency: 8, memory_per_query_bytes: 1.5 * 1024 ** 3, time_limit_seconds: 1800 }, "en-US"),
    ).toEqual({ concurrency: "8", memoryGib: "1.5 GB", timeLimitMin: "30 minutes" });
    expect(limitTexts({ time_limit_seconds: 60 }, "en-US").timeLimitMin).toBe("1 minute");
    expect(limitTexts({ time_limit_seconds: 90 }, "en-US").timeLimitMin).toBe("1.5 minutes");
  });
});

describe("a connection", () => {
  const S: ComputeSession = {
    id: "s-1",
    opened_at: "2026-11-28T17:00:00Z",
    principal: { id: "u-1", kind: "person", name: "Arjun Rao", agent: false },
    client: "pyspark",
    client_detail: "PySpark 4.0",
    running: false,
    idle_since: "2026-11-28T17:37:00Z",
    closable: true,
  };
  it("says the program and what it does", () => {
    expect(sessionLine(S, NOW)).toBe("PySpark 4.0, idle for 4 min");
    expect(sessionLine({ ...S, client_detail: null }, NOW)).toBe("PySpark, idle for 4 min");
    expect(sessionLine({ ...S, running: true, job_run_id: "r-1", client: "job" }, NOW)).toBe("Job, running a query");
    expect(sessionLine({ ...S, principal: { ...S.principal, agent: true }, client: "mcp" }, NOW)).toBe(
      "AI agent, idle for 4 min",
    );
    expect(sessionLine({ ...S, idle_since: null }, NOW)).toBe("PySpark 4.0, connected");
  });
});

describe("what happened", () => {
  const list = (...of: [string, string?][]): ComputeEvent[] =>
    of.map(([reason, message = ""], i) => ({
      seq: of.length - i,
      reason,
      message,
      at: "2026-11-28T14:02:00Z",
    }));
  const said = (...of: [string, string?][]) => happened(list(...of)).map((h) => h.text);

  it("leaves out the steps on the way", () => {
    expect(
      said(
        ["MemberStopped"],
        ["MemberDraining"],
        ["IdleStop", "stopped after 1800 s with no query"],
        ["MemberRunning"],
      ),
    ).toEqual(["Stopped after 30 minutes without a query", "Started"]);
    expect(said(["MemberStarting"], ["MemberQueued"], ["MemberCreated"], ["SomethingNew"])).toEqual([]);
  });
  it("says an idle stop without its time when the server did not", () => {
    expect(said(["IdleStop", "stopped"])).toEqual(["Stopped after some time without a query"]);
    expect(said(["IdleStop", "stopped after 45 s with no query"])).toEqual(["Stopped after 45 s without a query"]);
  });
  it("counts the start of the new member as part of an engine change, and no other start", () => {
    expect(said(["UpgradeSwitched"], ["MemberRunning"], ["MemberRunning"])).toEqual([
      "Moved to another engine version",
      "Started",
    ]);
  });
  it("lists the newest first whatever the order they came in", () => {
    const events = list(["CrashLoop"], ["MemberFailed"], ["MemberCrashed"], ["Spec"]);
    const rows = happened([...events].reverse());
    expect(rows.map((r) => r.id)).toEqual([4, 3, 2, 1]);
  });
});
