// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  badgeClass,
  bytes,
  detailTabs,
  healthText,
  idleCell,
  listFilters,
  listSearch,
  minutesText,
  price,
  refusalText,
  rights,
  rowAction,
  since,
  sizeLine,
  STATES,
  stateView,
  stoppedRun,
  takesSessions,
  type Compute,
  type ComputeSize,
  type StartRefusal,
} from "./model";

const XS: ComputeSize = {
  name: "XS",
  cpu: 4,
  memory_bytes: 16 * 1024 ** 3,
  local_disk_bytes: 100 * 1024 ** 3,
  machines: 1,
  available: true,
};
type Row = Pick<Compute, "state" | "privileges" | "start_refusal" | "backend">;
const row = (r: Partial<Row>): Row => ({
  state: "running",
  privileges: ["USE"],
  start_refusal: null,
  backend: "local",
  ...r,
});

describe("stateView", () => {
  it("gives every page state a word and a tone, distinct words", () => {
    const words = STATES.map((s) => stateView(s).word);
    expect(new Set(words).size).toBe(STATES.length);
    expect(stateView("running")).toEqual({ word: "Running", tone: "ok", busy: false });
    expect(stateView("failed")).toMatchObject({ tone: "err", busy: false });
    expect(stateView("failed_restarting")).toMatchObject({ word: "Failed, restarting", tone: "warn", busy: true });
    expect(stateView("stopped")).toMatchObject({ tone: "plain", busy: false });
    for (const s of ["starting", "queued", "upgrading", "stopping"] as const) expect(stateView(s).busy).toBe(true);
  });
  it("draws plain as the bare badge", () => {
    expect(badgeClass("plain")).toBe("k-badge");
    expect(badgeClass("ok")).toBe("k-badge k-badge--ok");
  });
  it("has a sentence for every refusal", () => {
    const all: StartRefusal[] = [
      "plan",
      "spending_cap",
      "quota",
      "crash_loop",
      "certificate_unavailable",
      "stopped_by_user",
    ];
    expect(new Set(all.map(refusalText)).size).toBe(all.length);
  });
});

describe("rights and the row's action (stop MANAGE)", () => {
  it("maps privileges", () => {
    expect(rights({ privileges: ["USE"] })).toEqual({ start: false, stop: false, manage: false });
    expect(rights({ privileges: ["USE", "RUN"] })).toEqual({ start: true, stop: false, manage: false });
    expect(rights({ privileges: ["USE", "RUN", "MANAGE"] })).toEqual({ start: true, stop: true, manage: true });
  });
  it("a viewer sees no Stop and no Start", () => {
    expect(rowAction(row({ state: "running" }))).toBeNull();
    expect(rowAction(row({ state: "stopped" }))).toBeNull();
  });
  it("RUN starts a stopped compute but cannot stop a running one", () => {
    expect(rowAction(row({ state: "stopped", privileges: ["RUN"] }))).toBe("start");
    expect(rowAction(row({ state: "running", privileges: ["RUN"] }))).toBeNull();
  });
  it("MANAGE stops one that runs or is on its way, not one already stopping", () => {
    const p = ["USE", "RUN", "MANAGE"];
    for (const state of ["running", "starting", "queued", "upgrading", "failed_restarting"] as const)
      expect(rowAction(row({ state, privileges: p }))).toBe("stop");
    expect(rowAction(row({ state: "stopping", privileges: p }))).toBeNull();
    expect(rowAction(row({ state: "failed", privileges: p }))).toBe("start");
  });
  it("Start lifts stopped_by_user and crash_loop; any other refusal hides it", () => {
    const p = ["RUN"];
    expect(rowAction(row({ state: "stopped", privileges: p, start_refusal: "stopped_by_user" }))).toBe("start");
    expect(rowAction(row({ state: "stopped", privileges: p, start_refusal: "quota" }))).toBeNull();
    expect(rowAction(row({ state: "failed", privileges: p, start_refusal: "crash_loop" }))).toBe("start");
    expect(rowAction(row({ state: "failed", privileges: p, start_refusal: "certificate_unavailable" }))).toBeNull();
    expect(rowAction(row({ state: "failed", privileges: ["USE"], start_refusal: "crash_loop" }))).toBeNull();
  });
  it("a run refused by a stopped compute names it only when Start helps", () => {
    const failure = { class: "KRISHIV_COMPUTE_STOPPED" };
    const crashed = row({ state: "failed", privileges: ["USE", "RUN"], start_refusal: "crash_loop" }) as Compute;
    expect(stoppedRun(failure, crashed)).toBe(crashed);
    expect(stoppedRun({ class: "UNRESOLVED_COLUMN" }, crashed)).toBeNull();
    expect(stoppedRun(undefined, crashed)).toBeNull();
    expect(stoppedRun(failure, null)).toBeNull();
    expect(stoppedRun(failure, { ...crashed, privileges: ["USE"] })).toBeNull();
    expect(stoppedRun(failure, { ...crashed, start_refusal: "quota" })).toBeNull();
  });
  it("a registered compute is not ours to stop", () => {
    expect(rowAction(row({ state: "running", privileges: ["MANAGE"], backend: "registered" }))).toBeNull();
  });
});

describe("sizes and prices", () => {
  it("writes the size line from the list, or the bare name", () => {
    expect(sizeLine("XS", [XS], "en")).toBe("XS, 4 vCPU, 16 GiB");
    expect(sizeLine("XL", [XS], "en")).toBe("XL");
    expect(bytes(512 * 1024 ** 2, "en")).toBe("512 MiB");
    expect(bytes(1.5 * 1024 ** 3, "en")).toBe("1.5 GiB");
  });
  it("has a price only in the cloud", () => {
    expect(price(XS)).toBeNull();
    expect(price({ ...XS, credits_per_hour: 1 })).toBe("1 credit");
    expect(price({ ...XS, credits_per_hour: 2 })).toBe("2 credits");
    expect(price(undefined)).toBeNull();
  });
});

describe("idle stop (null = always on)", () => {
  const now = Date.parse("2026-11-28T12:00:00Z");
  it("counts down while running with a deadline", () => {
    expect(idleCell({ idle_timeout: 1800, idle_stop_at: "2026-11-28T12:21:10Z", state: "running" }, now)).toBe(
      "in 22 min",
    );
    expect(idleCell({ idle_timeout: 1800, idle_stop_at: "2026-11-28T11:59:00Z", state: "running" }, now)).toBe(
      "in 1 min",
    );
  });
  it("says the setting otherwise, and Never for always on", () => {
    expect(idleCell({ idle_timeout: 1800, idle_stop_at: null, state: "stopped" }, now)).toBe("after 30 min");
    expect(idleCell({ idle_timeout: 3600, idle_stop_at: null, state: "stopped" }, now)).toBe("after 1 hour");
    expect(idleCell({ idle_timeout: null, idle_stop_at: null, state: "running" }, now)).toBe("Never");
  });
  it("writes durations", () => {
    expect(minutesText(15)).toBe("15 min");
    expect(minutesText(15, true)).toBe("15 minutes");
    expect(minutesText(1, true)).toBe("1 minute");
    expect(minutesText(120)).toBe("2 hours");
    expect(minutesText(90)).toBe("90 min");
    expect(since("2026-11-28T08:21:00Z", now)).toBe("3 h 39 min");
    expect(since("2026-11-28T11:48:00Z", now)).toBe("12 min");
  });
});

describe("a registered compute's health (CS3)", () => {
  it("is a ninth state word with the error tone", () => {
    expect(STATES).toContain("unreachable");
    expect(stateView("unreachable")).toEqual({ word: "Unreachable", tone: "err", busy: false });
  });
  it("says why it is unreachable, a missing reason as not checked", () => {
    expect(healthText("connection_refused")).toBe("connection refused");
    expect(healthText("not_checked")).toBe("not checked yet");
  });
});

describe("views are read only while a member takes sessions", () => {
  it.each(["running", "upgrading"] as const)("%s: read", (s) => expect(takesSessions(s)).toBe(true));
  it.each(["starting", "queued", "stopping", "failed_restarting", "failed", "stopped", "unreachable"] as const)(
    "%s: not read",
    (s) => expect(takesSessions(s)).toBe(false),
  );
});

describe("the detail's tabs", () => {
  const open = { sessions: true, workload: true, events: true, roots: true };
  const docker = { backend: "docker" } as const;
  it("are all there once the server answers their routes", () => {
    expect(detailTabs(docker, open)).toEqual([
      "overview",
      "queries",
      "sessions",
      "workload",
      "events",
      "access",
      "settings",
    ]);
  });
  it.each(["sessions", "workload", "events"] as const)("leave out %s while its route is not served", (part) => {
    expect(detailTabs(docker, { ...open, [part]: false })).not.toContain(part);
  });
  it("give a registered compute no Workload", () => {
    expect(detailTabs({ backend: "registered" }, open)).toEqual([
      "overview",
      "queries",
      "sessions",
      "events",
      "access",
      "settings",
    ]);
  });
});

describe("the list's filters in the address", () => {
  it("come back from the address they were written to", () => {
    const f = { name: "etl m", state: "stopped", kind: "job" } as const;
    expect(listSearch(f)).toBe("?name=etl+m&state=stopped&kind=job");
    expect(listFilters(new URLSearchParams(listSearch(f)))).toEqual(f);
  });
  it("leave the address bare when nothing is narrowed", () => {
    expect(listSearch({ name: "  ", state: "", kind: "" })).toBe("");
  });
  it("ignore a state that does not exist", () => {
    expect(listFilters(new URLSearchParams("state=asleep"))).toEqual({ name: "", state: "", kind: "" });
  });
});
