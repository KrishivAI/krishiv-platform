// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  accepted,
  bodyOf,
  type Draft,
  draftOf,
  eventsOf,
  notDone,
  problems,
  refusal,
  stateOf,
  urlProblem,
  type Webhook,
} from "./model";

const HOOK: Webhook = {
  id: "whk_1",
  name: "deploys",
  url: "https://hooks.example/in",
  events: ["run.state", "beta.signal"],
  state: "active",
  state_reason: null,
  owner: "usr_asha",
  version: 3,
  created_at: "2026-11-02T09:00:00Z",
  updated_at: "2026-11-02T09:00:00Z",
};
const draft = (over: Partial<Draft> = {}): Draft => ({ ...draftOf(HOOK), ...over });
const failure = (status: number, code = "x") =>
  new ApiError(status, { code, message: "`url` has a host name that does not resolve.", support_id: "s" });

describe("the form", () => {
  it("keeps an event type it does not list as text, and sends every type once", () => {
    expect(draftOf(HOOK)).toMatchObject({ events: ["run.state"], other: "beta.signal" });
    expect(eventsOf(draft({ other: "beta.signal, run.state\nbeta.signal" }))).toEqual(["run.state", "beta.signal"]);
    expect(bodyOf(draft({ name: " deploys ", url: " https://a.example " }))).toEqual({
      name: "deploys",
      url: "https://a.example",
      events: ["run.state", "beta.signal"],
    });
  });

  it("accepts a good draft and names each bad field", () => {
    expect(problems(draft())).toEqual({});
    expect(Object.keys(problems(draftOf()))).toEqual(["name", "url", "events"]);
    for (const name of ["1st", "a b", "-a", "a".repeat(64)]) expect(problems(draft({ name }))).toHaveProperty("name");
    expect(problems(draft({ name: "a".repeat(63) }))).toEqual({});
    for (const other of ["run", "Run.state", "run..state", `a.${"b".repeat(99)}`])
      expect(problems(draft({ other }))).toHaveProperty("other");
    const many = (n: number) => Array.from({ length: n }, (_, i) => `beta.e${i}`).join(" ");
    expect(problems(draft({ events: [], other: many(100) }))).toEqual({});
    expect(problems(draft({ events: [], other: many(101) }))).toHaveProperty("events");
  });

  it("takes only a full https address without a user", () => {
    expect(urlProblem(" https://a.example/x?y=1 ")).toBeUndefined();
    const bad = ["", "a.example", "http://a.example", "https://", "https://u:p@a.example", "https://u@a.example"];
    for (const url of [...bad, `https://a.example/${"x".repeat(2048)}`]) expect(urlProblem(url), url).toBeTruthy();
  });
});

describe("a refusal", () => {
  it("says nothing was made only when the server itself has no store", () => {
    expect(refusal(failure(503, "unavailable"), true, "d").text).toContain("Nothing was created");
    for (const error of [failure(503), failure(500), new TypeError("network")])
      expect(refusal(error, true, "d").text).toContain("may or may not be created");
    expect(refusal(failure(503, "unavailable"), false, "d").text).toContain("d may or may not be changed");
  });

  it("offers the newer version on a 412, and passes on the server's reason", () => {
    expect(refusal(failure(412), false, "d").stale).toBe(true);
    expect(refusal(failure(409), true, "d").text).toContain("already has a webhook named d");
    expect(refusal(failure(403), true, "d").text).toContain("Only an admin");
    expect(refusal(failure(404), false, "d").text).toContain("no longer there");
    expect(refusal(failure(400), true, "d").text).toContain("does not resolve");
  });

  it("of a row's action names the webhook", () => {
    for (const error of [failure(412), failure(404), failure(400), failure(502), new TypeError("network")])
      expect(notDone(error, "deploys")).toContain("deploys");
    expect(notDone(failure(403), "deploys")).toContain("Only an admin");
  });
});

describe("a state", () => {
  it("reads in words, with the reason the server stopped it", () => {
    expect(stateOf(HOOK)).toEqual({ text: "Sending", badge: "k-badge--ok" });
    expect(stateOf({ state: "paused", state_reason: null })).toEqual({ text: "Paused", badge: "", why: undefined });
    expect(stateOf({ state: "paused", state_reason: "owner_gone" }).why).toContain("owner");
    expect(stateOf({ state: "failing", state_reason: "retries_exhausted" }).why).toContain("24 hours");
    const later = { state: "resting", state_reason: "tired" } as unknown as Webhook;
    expect(stateOf(later)).toMatchObject({ text: "Other (resting)", why: "The server stopped it (tired)." });
  });

  it("of a delivery is accepted for a 2xx answer only", () => {
    expect([200, 204, 299].every(accepted)).toBe(true);
    expect([null, undefined, 199, 301, 500].some(accepted)).toBe(false);
  });
});
