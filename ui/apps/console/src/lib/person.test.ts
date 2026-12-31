// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { beforeEach, expect, it, vi } from "vitest";

let person: typeof import("./person.ts");
let dropped: number;
beforeEach(async () => {
  vi.resetModules();
  person = await import("./person.ts");
  dropped = 0;
  person.onOtherPerson(() => dropped++);
});

it("drops what was typed when another person is known, not when the same one is", () => {
  person.personIs({ id: "asha" });
  person.personIs({ id: "asha" });
  expect(dropped).toBe(0);
  person.personIs({ id: "ben" });
  expect(dropped).toBe(1);
});

it("drops what was typed while nobody could be known", () => {
  person.personIs(null);
  expect(person.heldForSomeone()).toBe(true);
  expect(dropped).toBe(0);
  person.personIs({ id: "ben" });
  expect(dropped).toBe(1);
});

it("does not call one that stopped", () => {
  let other = 0;
  person.onOtherPerson(() => other++)();
  person.personIs({ id: "asha" });
  person.personIs(null);
  expect([dropped, other]).toEqual([1, 0]);
});
