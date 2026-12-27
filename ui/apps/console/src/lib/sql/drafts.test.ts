// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { addToDraft, drafts, onDraftAdded, startDraft, starterOf, startText } from "./drafts.ts";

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
