// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, test } from "vitest";
import { amountText, namesText, readers, updatedText } from "./tables.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");

describe("amountText", () => {
  test("says every digit below a million, and words from there on", () => {
    expect(amountText(5, "en")).toBe("5");
    expect(amountText(999_999, "en")).toBe("999,999");
    expect(amountText(4_123_456, "en")).toBe("4.1 million");
  });
});

describe("updatedText", () => {
  test("says the time for today and the day alone for longer ago", () => {
    expect(updatedText("2026-11-28T05:40:00Z", NOW, "en")).toMatch(/^today at /);
    expect(updatedText("2026-11-02T05:40:00Z", NOW, "en-GB")).toBe("2 November");
    expect(updatedText("2025-11-02T05:40:00Z", NOW, "en-GB")).toBe("2 November 2025");
  });
  test("says nothing for a time that cannot be read", () => {
    expect(updatedText("soon", NOW, "en")).toBe("");
  });
});

test("namesText names each once, and counts what is past the limit", () => {
  expect(namesText(["a", "b", "a"])).toBe("a, b");
  expect(namesText(["a", "b", "c", "d"], 2)).toMatch(/^a, b\b.*2/);
});

test("readers are the owner and whom a grant lets read, each once", () => {
  const who = (name: string) => ({ id: `id_${name}`, name, kind: "user" }) as never;
  const grant = (name: string, verb: string) => ({ grantee: who(name), verb }) as never;
  expect(
    readers({
      owner: who("Asha"),
      items: [grant("Asha", "MANAGE"), grant("Ben", "READ"), grant("Cem", "WRITE")],
    } as never),
  ).toEqual(["Asha", "Ben"]);
});
