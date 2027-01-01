// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, test } from "vitest";
import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
import { amountText, madeBySomebody, namesText, othersIn, readers, updatedText } from "./tables.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");

describe("amountText", () => {
  test("says every digit below a million, and words from there on", () => {
    expect(amountText(5, "en")).toBe("5");
    expect(amountText(999_999, "en")).toBe("999,999");
    expect(amountText(4_123_456, "en")).toBe("4.1 million");
  });
});

describe("updatedText", () => {
  afterEach(() => setTimeZone(undefined));
  test("says the time for today and the day alone for longer ago", () => {
    setTimeZone("UTC");
    expect(updatedText("2026-11-28T05:40:00Z", NOW, "en")).toMatch(/^today at /);
    expect(updatedText("2026-11-02T05:40:00Z", NOW, "en-GB")).toBe("2 November");
    expect(updatedText("2025-11-02T05:40:00Z", NOW, "en-GB")).toBe("2 November 2025");
  });
  test("the day and the year are those of the person's time zone, not of the browser's", () => {
    setTimeZone("Asia/Kolkata");
    expect(updatedText("2026-11-02T20:00:00Z", NOW, "en-GB")).toBe("3 November");
    expect(updatedText("2025-12-31T20:00:00Z", NOW, "en-GB")).toBe("1 January");
    setTimeZone("America/New_York");
    expect(updatedText("2026-01-01T02:00:00Z", NOW, "en-GB")).toBe("31 December 2025");
  });
  test("says nothing for a time that cannot be read", () => {
    expect(updatedText("soon", NOW, "en")).toBe("");
  });
});

test("namesText names each once, and counts what is past the limit", () => {
  expect(namesText(["a", "b", "a"])).toBe("a, b");
  expect(namesText(["a", "b", "c", "d"], 2)).toMatch(/^a, b\b.*2/);
  expect(namesText(["a", "b", "c", "d"], 2, true)).toBe("a, b and more");
  expect(namesText([], 2, true)).toBe("");
});

test("readers are the owner and whom a grant lets read, each once", () => {
  const who = (name: string) => ({ id: `id_${name}`, name, kind: "user" }) as never;
  const grant = (name: string, verb: string) => ({ grantee: who(name), verb }) as never;
  expect(
    readers({
      owner: who("Asha"),
      items: [grant("Asha", "MANAGE"), grant("Ben", "READ"), grant("Cem", "WRITE")],
      warnings: [],
    } as never),
  ).toEqual(["Asha", "Ben"]);
  // A grant below a schema or catalog that the person may not use lets nobody read.
  expect(
    readers({
      owner: who("Asha"),
      items: [grant("Ben", "READ"), grant("Dee", "READ")],
      warnings: [{ code: "parent_not_visible", grantee: who("Ben") }],
    } as never),
  ).toEqual(["Asha", "Dee"]);
});

test("a schema somebody made is told from those that every workspace has", () => {
  expect(madeBySomebody({ name: "sales", personal_of: null })).toBe(true);
  expect(madeBySomebody({ name: "shared", personal_of: null })).toBe(false);
  expect(madeBySomebody({ name: "__workspace" })).toBe(false);
  expect(madeBySomebody({ name: "asha", personal_of: "usr_asha" })).toBe(false);
});

test("what somebody made is counted, not what every schema has from the start", () => {
  const files = { kind: "volume", name: "files" };
  const mine = { name: "asha", personal_of: "usr_asha" };
  expect(othersIn(mine, [files])).toBe(0);
  expect(othersIn(mine, [files, { kind: "volume", name: "photos" }, { kind: "function", name: "clean" }])).toBe(2);
  // Only a person's own schema starts with that volume.
  expect(othersIn({ name: "sales", personal_of: null }, [files])).toBe(1);
  expect(othersIn({ name: "__workspace" }, [files])).toBe(0);
  // Tables have rows of their own.
  expect(othersIn(mine, [{ kind: "table", name: "orders" }])).toBe(0);
});
