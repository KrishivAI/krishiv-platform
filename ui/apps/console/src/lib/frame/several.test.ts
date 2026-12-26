// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { inWorkspace, isOnlyWorkspace, setWorkspaceRead, severalWorkspaces, workspacesShown } from "./several.svelte.ts";

const list = (n: number, next?: string) => ({
  data: { items: Array.from({ length: n }, (_, i) => ({ name: `w${i}` })), next_page_token: next ?? null },
});

test("one workspace is hidden; none, several and a list with a next page are not", () => {
  expect(workspacesShown(list(1))).toBe(false);
  expect(workspacesShown(list(0))).toBe(true);
  expect(workspacesShown(list(2))).toBe(true);
  expect(workspacesShown(list(1, "more"))).toBe(true);
});

test("nothing is decided before the list is read, and a failed read hides nothing", () => {
  expect(workspacesShown({})).toBeUndefined();
  expect(workspacesShown({ isError: true })).toBe(true);
  // A read again that failed keeps what the list said.
  expect(workspacesShown({ ...list(1), isError: true })).toBe(false);
});

test("an edition for several workspaces shows them with only one", () => {
  expect(workspacesShown(list(1), true)).toBe(true);
  expect(workspacesShown({}, true)).toBe(true);
  expect(workspacesShown(list(1), false)).toBe(false);
});

test("a title names the workspace only where there are several", () => {
  expect(inWorkspace("acme")).toBe("");
  setWorkspaceRead(list(2));
  expect(inWorkspace("acme")).toBe("acme · ");
  expect(inWorkspace(undefined)).toBe("");
  setWorkspaceRead({});
  expect(severalWorkspaces()).toBe(true);
  setWorkspaceRead(list(1));
  expect(inWorkspace("acme")).toBe("");
});

test("the one workspace is known by its name, and no other is", () => {
  setWorkspaceRead(list(1));
  expect(isOnlyWorkspace("w0")).toBe(true);
  expect(isOnlyWorkspace("gone")).toBe(false);
  expect(isOnlyWorkspace(undefined)).toBe(false);
  // Kept while the list is read again.
  setWorkspaceRead({});
  expect(isOnlyWorkspace("w0")).toBe(true);
  setWorkspaceRead(list(2));
  expect(isOnlyWorkspace("w0")).toBe(false);
});

test("no page title writes the workspace itself", () => {
  const sources = import.meta.glob<string>("/src/**/*.svelte", { query: "?raw", import: "default", eager: true });
  const titles = Object.entries(sources).flatMap(([path, text]) =>
    [...text.matchAll(/<title\s*>([\s\S]*?)<\/title\s*>/g)].map((t) => ({ path, title: t[1] ?? "" })),
  );
  expect(titles.length).toBeGreaterThan(40);
  const naming = titles.filter(({ title }) => /\{(ws|page\.params\.ws)\}/.test(title));
  expect(naming.map((t) => t.path)).toEqual([]);
});
