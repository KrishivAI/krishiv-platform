// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { inWorkspace, namesWorkspace, setWorkspaceRead, severalWorkspaces, workspacesShown } from "./several.svelte.ts";

const list = (n: number, next?: string) => ({
  data: {
    items: Array.from({ length: n }, (_, i) => ({ id: `id${i}`, name: `w${i}` })),
    next_page_token: next ?? null,
  },
});

test("one workspace is hidden; none, several and a list with a next page are not", () => {
  expect(workspacesShown(list(1))).toBe(false);
  expect(workspacesShown(list(0))).toBe(true);
  expect(workspacesShown(list(2))).toBe(true);
  expect(workspacesShown(list(1, "more"))).toBe(true);
});

test("a lone workspace that is deleted hides nothing; one still being created does", () => {
  const lone = (state: string) => ({ data: { items: [{ name: "w0", state }] } });
  expect(workspacesShown(lone("deleted"))).toBe(true);
  expect(workspacesShown(lone("creating"))).toBe(false);
  expect(workspacesShown(lone("active"))).toBe(false);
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
  setWorkspaceRead({});
  expect(inWorkspace("acme")).toBe("");
  setWorkspaceRead(list(2));
  expect(inWorkspace("acme")).toBe("acme · ");
  expect(inWorkspace(undefined)).toBe("");
  // The reads were emptied by a sign-out: the last person's answer is gone.
  setWorkspaceRead({});
  expect(severalWorkspaces()).toBeUndefined();
  expect(inWorkspace("acme")).toBe("");
  setWorkspaceRead(list(1));
  expect(inWorkspace("acme")).toBe("");
});

test("past events leave out the one workspace, also under an earlier name, and name any other", () => {
  setWorkspaceRead(list(1));
  expect(namesWorkspace({ id: "id0", name: "w0" })).toBe(false);
  expect(namesWorkspace({ id: "id0", name: "earlier" })).toBe(false);
  expect(namesWorkspace({ name: "w0" })).toBe(false);
  expect(namesWorkspace({ id: "id9", name: "gone" })).toBe(true);
  setWorkspaceRead(list(2));
  expect(namesWorkspace({ id: "id0", name: "w0" })).toBe(true);
  setWorkspaceRead({});
  expect(namesWorkspace({ id: "id0", name: "w0" })).toBe(false);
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
