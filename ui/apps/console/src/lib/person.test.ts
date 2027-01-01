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

it("stops work of more than one request when the session is another one", async () => {
  person.personIs({ id: "asha" });
  const same = person.sameSession();
  person.personIs({ id: "asha" });
  await same();
  person.personIs({ id: "ben" });
  const refused = new Error("taken");
  await expect(same(refused)).rejects.toBe(refused);
  const second = person.sameSession();
  await second();
  // Signed out: nobody else is known yet.
  person.sessionEnded();
  await expect(second()).rejects.toThrow("The session ended.");
});

it("knows whom a write is for, also after their session ended, until the next one is known", () => {
  expect(person.personKnown()).toBeUndefined();
  person.personIs({ id: "asha" });
  person.sessionEnded();
  expect(person.personKnown()).toBe("asha");
  person.personIs({ id: "ben" });
  expect(person.personKnown()).toBe("ben");
  person.personIs(null);
  expect(person.personKnown()).toBeUndefined();
});

it("reads again who is signed in only when it took it to be somebody, and never fails", async () => {
  const read = vi.fn(() => Promise.resolve(person.personIs({ id: "ben" })));
  person.readPersonBy(read);
  await person.readPersonAgain();
  expect(read).not.toHaveBeenCalled();
  person.personIs({ id: "asha" });
  const same = person.sameSession();
  await person.readPersonAgain();
  expect(read).toHaveBeenCalledOnce();
  expect(dropped).toBe(1);
  await expect(same()).rejects.toThrow("The session ended.");
  person.readPersonBy(() => Promise.reject(new Error("no answer")));
  await person.readPersonAgain();
  expect(person.personKnown()).toBe("ben");
});

it("reads who is signed in after a write that found nobody, and after no other error", () => {
  const read = vi.fn(() => Promise.resolve());
  person.readPersonBy(read);
  person.personIs({ id: "asha" });
  for (const other of [undefined, null, new Error("x"), { status: 403 }]) person.signInAfter(other);
  expect(read).not.toHaveBeenCalled();
  person.signInAfter({ status: 401 });
  expect(read).toHaveBeenCalledOnce();
});

it("goes on for the same person after a new sign-in, and stops for another one", async () => {
  const early = person.samePerson();
  person.personIs({ id: "asha" });
  const same = person.samePerson();
  person.sessionEnded();
  person.personIs({ id: "asha" });
  await Promise.all([early(), same()]);
  person.personIs({ id: "ben" });
  await expect(same()).rejects.toThrow("Another person is signed in.");
  await expect(early()).rejects.toThrow("Another person is signed in.");
});

it("does not call one that stopped", () => {
  let other = 0;
  person.onOtherPerson(() => other++)();
  person.personIs({ id: "asha" });
  person.personIs(null);
  expect([dropped, other]).toEqual([1, 0]);
});
