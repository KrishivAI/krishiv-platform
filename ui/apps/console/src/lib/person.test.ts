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
  expect(dropped).toBe(0);
  person.personIs({ id: "ben" });
  expect(dropped).toBe(1);
});

it("stops work of more than one request when the session is another one", () => {
  person.personIs({ id: "asha" });
  const same = person.sameSession();
  person.personIs({ id: "asha" });
  same();
  person.personIs({ id: "ben" });
  const refused = new Error("taken");
  expect(() => same(refused)).toThrow(refused);
  const second = person.sameSession();
  second();
  // Signed out: nobody else is known yet.
  person.sessionEnded();
  expect(() => second()).toThrow("The session ended.");
});

it("does not call one that stopped", () => {
  let other = 0;
  person.onOtherPerson(() => other++)();
  person.personIs({ id: "asha" });
  person.personIs(null);
  expect([dropped, other]).toEqual([1, 0]);
});
