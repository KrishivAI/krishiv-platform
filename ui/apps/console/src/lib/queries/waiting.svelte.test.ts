// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { flushSync } from "svelte";
import { afterEach, describe, expect, test } from "vitest";
import { NewRows } from "./waiting.svelte.ts";

let stop: (() => void) | undefined;
afterEach(() => stop?.());

/** A list on screen; `read` is what the server answers next. */
function open(first: { list?: string; rows: string; current?: boolean }) {
  let list = $state(first.list ?? "all");
  let rows = $state(first.rows);
  let current = $state(first.current ?? true);
  let of!: NewRows<{ key: string }>;
  stop = $effect.root(() => {
    of = new NewRows(() => ({ list, rows: [...rows].map((key) => ({ key })), current }));
  });
  flushSync();
  const text = (part: { key: string }[]) => part.map((r) => r.key).join("");
  return {
    read(next: { list?: string; rows?: string; current?: boolean }) {
      list = next.list ?? list;
      rows = next.rows ?? rows;
      current = next.current ?? current;
      flushSync();
    },
    show(keys: string) {
      of.show([...keys].map((key) => ({ key })));
      flushSync();
    },
    showWaiting() {
      of.show(of.waiting);
      flushSync();
    },
    get now() {
      return [text(of.shown), text(of.waiting)];
    },
  };
}

describe("a list on screen that is read again", () => {
  test("the first rows show; later ones above them wait until asked for", () => {
    const list = open({ rows: "" });
    list.read({ rows: "ab" });
    expect(list.now).toEqual(["ab", ""]);
    list.read({ rows: "nab" });
    expect(list.now).toEqual(["ab", "n"]);
    list.read({ rows: "onab" });
    expect(list.now).toEqual(["ab", "on"]);
    list.showWaiting();
    expect(list.now).toEqual(["onab", ""]);
  });

  test("a further page shows, and its rows are known from then on", () => {
    const list = open({ rows: "ab" });
    list.read({ rows: "abcd" });
    expect(list.now).toEqual(["abcd", ""]);
    list.read({ rows: "abcnd" });
    expect(list.now).toEqual(["abcd", "n"]);
  });

  test("a waiting row that leaves is gone; a shown one that leaves takes nothing along", () => {
    const list = open({ rows: "abc" });
    list.read({ rows: "nabc" });
    list.read({ rows: "ac" });
    expect(list.now).toEqual(["ac", ""]);
  });

  test("a row the person's own action moves here shows at once, before it is read", () => {
    const list = open({ rows: "ab" });
    list.show("x");
    list.read({ rows: "nxab" });
    expect(list.now).toEqual(["xab", "n"]);
  });

  test("another list is shown whole, and the rows kept from the list before do not count as its own", () => {
    const list = open({ rows: "ab" });
    list.read({ rows: "nab" });
    // Other filters: the rows of the list before stay on screen until the new ones are read.
    list.read({ list: "mine", current: false });
    list.read({ rows: "zb", current: true });
    expect(list.now).toEqual(["zb", ""]);
  });
});
