// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { addToDraft, drafts, onDraftAdded } from "./drafts.ts";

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
