// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it, vi } from "vitest";
import { personIs } from "#lib/person.ts";
import {
  addToDraft,
  changeJobsMade,
  forgetJob,
  jobOfQuery,
  draftJobs,
  drafts,
  draftTurn,
  draftValues,
  endDraft,
  givenValues,
  jobsMade,
  onDraftAdded,
  onJobsMade,
  startDraft,
  starterOf,
  startText,
} from "./drafts.ts";
import { withJob } from "./scheduled.ts";
import { DRAFT } from "./tabs.ts";
import { QueryValues } from "./query-values.svelte.ts";

it("a text given to the new query never replaces what the person typed", () => {
  addToDraft("acme", "SELECT 1\n");
  expect(drafts["acme"]).toBe("SELECT 1\n");
  addToDraft("acme", "SELECT 2\n");
  expect(drafts["acme"]).toBe("SELECT 1\n\nSELECT 2\n");
  expect(drafts["other"]).toBeUndefined();
});

it("tells a listener which workspace's new query gained text, until it stops", () => {
  const heard: string[] = [];
  const stop = onDraftAdded((ws) => heard.push(ws));
  addToDraft("beta", "SELECT 1\n");
  stop();
  addToDraft("beta", "SELECT 2\n");
  expect(heard).toEqual(["beta"]);
});

it("a table's name in the address becomes a query, quoted again, and nothing else does", () => {
  expect(startText("main.sales.order")).toBe("SELECT *\nFROM main.sales.`order`\nLIMIT 100");
  expect(startText("main.`a``b.c`")).toBe("SELECT *\nFROM main.`a``b.c`\nLIMIT 100");
  expect(startText("t; DROP TABLE x")).toBe("SELECT *\nFROM `t; DROP TABLE x`\nLIMIT 100");
  for (const bad of ["", ".", "a..b", "a.b.c.d"]) expect(startText(bad)).toBeUndefined();
});

it("a table's query takes the place of the console's own text, and goes under typed text once", () => {
  startDraft("gamma", "SELECT a", "starter");
  expect(drafts["gamma"]).toBe("SELECT a");
  expect(starterOf("gamma", "starter")).toBe("SELECT a");
  startDraft("gamma", "SELECT b", "starter");
  expect(drafts["gamma"]).toBe("SELECT b");
  drafts["gamma"] = "SELECT mine";
  expect(starterOf("gamma", "starter")).toBe("starter");
  startDraft("gamma", "SELECT c", "starter");
  startDraft("gamma", "SELECT c", "starter");
  expect(drafts["gamma"]).toBe("SELECT mine\n\nSELECT c");
  drafts["gamma"] = "starter";
  startDraft("gamma", "SELECT d", "starter");
  expect(drafts["gamma"]).toBe("SELECT d");
});

it("a text that is only a part of the typed one is added all the same", () => {
  drafts["delta"] = "SELECT 10";
  expect(startDraft("delta", "SELECT 1", "starter")).toBe(false);
  expect(drafts["delta"]).toBe("SELECT 10\n\nSELECT 1");
  startDraft("delta", "SELECT 1", "starter");
  expect(drafts["delta"]).toBe("SELECT 10\n\nSELECT 1");
});

it("says whether another text took the place of the console's own", () => {
  expect(startDraft("eps", "SELECT a", "starter")).toBe(true);
  expect(startDraft("eps", "SELECT a", "starter")).toBe(false);
  expect(startDraft("eps", "SELECT b", "starter")).toBe(true);
});

it("starts another new query once this one is saved", () => {
  const before = draftTurn("theta");
  addToDraft("theta", "SELECT 1");
  draftJobs["theta"] = { job: "job_1", expression: "0 6 * * *" };
  endDraft("theta");
  expect([drafts["theta"], draftJobs["theta"]]).toEqual([undefined, undefined]);
  expect(draftTurn("theta")).not.toBe(before);
});

it("keeps what was typed for the same person, and drops it when another one is known or nobody is", () => {
  const values = {} as (typeof givenValues)[string];
  const type = () => {
    drafts["zeta"] = "SELECT mine";
    draftValues["zeta"] = values;
    givenValues["sqry_a"] = values;
    draftJobs["zeta"] = job;
  };
  const job = { job: "job_1", expression: "0 6 * * *" };
  const held = () => [drafts["zeta"], draftValues["zeta"], givenValues["sqry_a"], draftJobs["zeta"]];
  type();
  personIs({ id: "asha" });
  personIs({ id: "asha" });
  expect(held()).toEqual(["SELECT mine", values, values, job]);
  personIs({ id: "ben" });
  expect(held()).toEqual([undefined, undefined, undefined, undefined]);
  type();
  personIs(null);
  expect(held()).toEqual([undefined, undefined, undefined, undefined]);
});

it("counts the same text with other values as another query", () => {
  const least = (value: string) => new QueryValues([{ name: "least", type: "long", default: value }]);
  const text = "SELECT :least";
  expect(startDraft("eta", text, "starter", least("1"))).toBe(true);
  draftValues["eta"] = least("1");
  const turn = draftTurn("eta");
  expect(startDraft("eta", text, "starter", least("1"))).toBe(false);
  expect(draftTurn("eta")).toBe(turn);
  draftValues["eta"] = least("1");
  expect(startDraft("eta", text, "starter", least("2"))).toBe(true);
  expect(draftTurn("eta")).not.toBe(turn);
});

it("gives the new query of another person another number", () => {
  personIs({ id: "asha" });
  const turn = draftTurn("theta");
  personIs({ id: "ben" });
  expect(draftTurn("theta")).not.toBe(turn);
});

it("jobs the browser's storage does not take are known while the console is open, each person's their own", () => {
  personIs({ id: "asha" });
  vi.stubGlobal("localStorage", {
    getItem: () => null,
    setItem: () => {
      throw new Error("full");
    },
    removeItem: () => {},
  });
  let heard = 0;
  const stop = onJobsMade(() => heard++);
  const [one, two] = [
    { job: "job_1", expression: "0 1 * * *", query: "q1" },
    { job: "job_2", expression: "0 2 * * *" },
  ];
  changeJobsMade("asha", "kappa", (held) => withJob(held, "query:one", one));
  changeJobsMade("asha", "kappa", (held) => withJob(held, DRAFT, two));
  stop();
  expect(jobsMade("asha", "kappa")).toEqual({ "query:one": one, [DRAFT]: two });
  expect(jobsMade("asha", "other")).toEqual({});
  expect(heard).toBe(2);
  // By the query's id it is known in whatever workspace's name the query shows.
  expect(jobOfQuery("asha", "q1")).toEqual(one);
  expect(jobOfQuery("asha", "q2")).toBeUndefined();
  expect(jobOfQuery("asha", undefined)).toBeUndefined();
  const three = { ...one, job: "job_3", query: "q3" };
  changeJobsMade("asha", "mu", (held) => withJob(held, "query:three", three));
  // Made again under another name of the workspace: the old job's end is not the new one's.
  const again = { ...three, job: "job_4" };
  changeJobsMade("asha", "nu", (held) => withJob(held, "query:three", again));
  forgetJob("asha", "mu", "query:three", three);
  expect([jobsMade("asha", "mu"), jobOfQuery("asha", "q3")]).toEqual([{}, again]);
  forgetJob("asha", "nu", "query:three", three);
  expect(jobsMade("asha", "nu")).toEqual({ "query:three": again });
  forgetJob("asha", "nu", "query:three", again);
  expect([jobsMade("asha", "nu"), jobOfQuery("asha", "q3")]).toEqual([{}, undefined]);
  expect(jobOfQuery("ben", "q1")).toBeUndefined();
  // The new query ended: its job is not of the next one.
  endDraft("kappa");
  expect(jobsMade("asha", "kappa")).toEqual({ "query:one": one });
  personIs({ id: "ben" });
  expect(jobsMade("ben", "kappa")).toEqual({});
  expect(jobsMade("asha", "kappa")).toEqual({});
  vi.unstubAllGlobals();
});
