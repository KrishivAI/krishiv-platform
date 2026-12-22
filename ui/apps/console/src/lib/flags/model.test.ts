// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { get } from "svelte/store";
import { expect, it } from "vitest";
import { flags, setFlags } from "#lib/flags.ts";
import { keys } from "#lib/query.ts";
import {
  carried,
  changes,
  defaultOf,
  filterFlags,
  type Flag,
  type FlagValue,
  placeOf,
  refreshFlags,
  stateOf,
  valuesOf,
  valueWord,
} from "./model";

const flag = (key: string, more: Partial<Flag> = {}): Flag => ({
  key,
  description: null,
  declared: true,
  variants: null,
  declared_default: false,
  default: null,
  client_visible: true,
  state: "active",
  version: 1,
  rules: [],
  ...more,
});

it("the list is searched by key and description, within a state", () => {
  const all = [
    flag("new_editor", { description: "The SQL editor of 0.3" }),
    flag("fast_scan", { state: "archived" }),
    flag("old_menu", { declared: false }),
  ];
  const found = (q: string, s: Parameters<typeof filterFlags>[2]) => filterFlags(all, q, s).map((f) => f.key);
  expect(found("", "all")).toEqual(["new_editor", "fast_scan", "old_menu"]);
  expect(found(" sql ", "all")).toEqual(["new_editor"]);
  expect(found("", "archived")).toEqual(["fast_scan"]);
  expect(found("", "undeclared")).toEqual(["old_menu"]);
  expect(found("editor", "archived")).toEqual([]);
});

it("a flag that is not declared is neither active nor archived, whatever its row says", () => {
  expect(stateOf(flag("a", { declared: false, state: "archived" }))).toBe("undeclared");
});

it("the default is the organization's, and the declared one while the flag is archived", () => {
  expect(defaultOf(flag("a"))).toBe(false);
  expect(defaultOf(flag("a", { default: true }))).toBe(true);
  expect(defaultOf(flag("a", { default: true, state: "archived" }))).toBe(false);
  expect(defaultOf(flag("a", { declared: false, declared_default: null }))).toBeNull();
});

it("values are On and Off, or the variants as they are named", () => {
  expect(valuesOf(flag("a")).map(valueWord)).toEqual(["On", "Off"]);
  expect(valuesOf(flag("a", { variants: ["compact", "wide"] })).map(valueWord)).toEqual(["compact", "wide"]);
});

it("a change sends only what differs, and null for what goes back to the declared", () => {
  const f = flag("a", { default: true, description: "Mine" });
  expect(changes(f, true, " Mine ")).toBeUndefined();
  expect(changes(f, false, "Mine")).toEqual({ default: false });
  expect(changes(f, null, "")).toEqual({ default: null, description: null });
  expect(changes(flag("a"), false, "")).toEqual({ default: false });
});

it("a form carried to a newer flag saves only what was typed", () => {
  const was = flag("a", { default: false, description: "Old" });
  const is = flag("a", { default: true, description: "Theirs", version: 2 });
  const value = carried<FlagValue | null>(false, was.default ?? null, is.default ?? null);
  expect(changes(is, value, carried("Mine", "Old", "Theirs"))).toEqual({ description: "Mine" });
  expect(changes(is, value, carried("Old", "Old", "Theirs"))).toBeUndefined();
  expect(carried<FlagValue | null>(null, false, true)).toBeNull();
});

it("a rule's place is the organization or the workspace's name, else its id", () => {
  const names = [{ id: "ws_1", name: "acme" }];
  expect(placeOf({ scope: "org", scope_id: "org_1" }, names)).toBe("Whole organization");
  expect(placeOf({ scope: "workspace", scope_id: "ws_1" }, names)).toBe("acme");
  expect(placeOf({ scope: "workspace", scope_id: "ws_2" }, names)).toBe("ws_2");
});

it("a change drops the values every workspace holds, and nothing else of a workspace", async () => {
  const client = new QueryClient();
  const held = [keys.flags(), keys.flag("a"), keys.workspaceFlags("acme"), keys.workspaceFlags("beta")];
  for (const k of [...held, keys.capabilities("acme")]) client.setQueryData(k, {});
  await refreshFlags(client);
  for (const k of held) expect(client.getQueryState(k)?.isInvalidated, k.join("/")).toBe(true);
  expect(client.getQueryState(keys.capabilities("acme"))?.isInvalidated).toBe(false);
});

it("the console's store has every flag off until values come, and again without them", () => {
  expect(get(flags)["new_editor"]).toBeUndefined();
  setFlags({ new_editor: true });
  expect(get(flags)["new_editor"]).toBe(true);
  setFlags(undefined);
  expect(get(flags)["new_editor"]).toBeUndefined();
});
