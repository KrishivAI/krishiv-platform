// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { applying, deploymentView, deployTook, inactiveName, personSearch, shortVersion } from "./model.ts";
import { actionText, jobOf, resourceView } from "./resources.ts";

describe("a deployment", () => {
  it("has a word and a tone for each state, and is busy only while it is applied", () => {
    const view = (state: string, cancel_asked = false) => deploymentView({ cancel_asked }, state);
    expect(view("applying")).toEqual({ word: "Applying", tone: "info", busy: true });
    expect(view("applying", true)).toEqual({ word: "Cancelling", tone: "warn", busy: true });
    expect(view("done")).toEqual({ word: "Done", tone: "ok", busy: false });
    expect(view("partial").tone).toBe("err");
    // Once it ended, the cancel that was asked for says nothing any more.
    expect(view("cancelled", true)).toEqual({ word: "Cancelled", tone: "warn", busy: false });
    expect(view("superseded").word).toBe("Replaced by a newer one");
    expect(view("of_a_newer_release")).toEqual({ word: "Unknown", tone: "plain", busy: false });
    expect(applying({ state: "applying" })).toBe(true);
    expect(applying({ state: "done" })).toBe(false);
    expect(applying(undefined)).toBe(false);
  });

  it("shows the start of its version", () => {
    expect(shortVersion(`sha256:${"c3".repeat(32)}`)).toBe("c3c3c3c3c3c3");
    expect(shortVersion("abc")).toBe("abc");
  });

  it("took the time to its end, or so far", () => {
    const created_at = "2026-11-27T09:00:00Z";
    const now = Date.parse("2026-11-27T09:01:00Z");
    expect(deployTook({ created_at, ended_at: "2026-11-27T09:00:42Z" }, now)).toBe(42_000);
    expect(deployTook({ created_at, ended_at: null }, now)).toBe(60_000);
    expect(deployTook({ created_at, ended_at: null }, now - 120_000)).toBe(0);
    expect(deployTook({ created_at: "", ended_at: null }, now)).toBeUndefined();
  });

  it("names who is no longer active", () => {
    const asha = { id: "usr_a", name: "Asha", active: true };
    const ravi = { id: "usr_r", name: "Ravi", active: false };
    expect(inactiveName(asha, ravi)).toBe("Ravi");
    expect(inactiveName(null, undefined, asha)).toBeUndefined();
  });

  it("keeps the person in its links", () => {
    expect(personSearch(undefined)).toBe("");
    expect(personSearch("usr_a&b")).toBe("?person=usr_a%26b");
  });
});

describe("a resource", () => {
  it("has a word for each state and action; a newer release's action is shown as sent", () => {
    expect(resourceView("failed").tone).toBe("err");
    expect(resourceView("done").tone).toBe("ok");
    expect(resourceView("not_run").tone).toBe("warn");
    expect(resourceView("pending").word).not.toBe(resourceView("new_state").word);
    expect(new Set(["create", "update", "delete"].map(actionText)).size).toBe(3);
    expect(actionText("replace")).toBe("replace");
  });

  it("links to its job while there is one", () => {
    const r = { action: "update", object_id: "job_1", state: "done" };
    expect(jobOf(r)).toBe("job_1");
    expect(jobOf({ ...r, object_id: "tbl_1" })).toBeUndefined();
    expect(jobOf({ ...r, object_id: null })).toBeUndefined();
    expect(jobOf({ ...r, action: "delete" })).toBeUndefined();
    expect(jobOf({ ...r, action: "delete", state: "failed" })).toBe("job_1");
  });
});
