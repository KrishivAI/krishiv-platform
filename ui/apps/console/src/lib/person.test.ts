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

it("asks who is signed in before more is sent: another tab may have changed that", async () => {
  person.personIs({ id: "asha" });
  const same = person.sameSession();
  let now = "asha";
  person.readPersonBy(() => Promise.resolve(person.personIs({ id: now })));
  await same();
  now = "ben";
  await expect(same()).rejects.toThrow("The session ended.");
  const unread = new Error("no answer");
  person.readPersonBy(() => Promise.reject(unread));
  await expect(person.sameSession()(new Error("taken"))).rejects.toBe(unread);
});

it("goes on for the same person after a new sign-in, and stops for another one", async () => {
  const early = person.samePerson();
  person.personIs({ id: "asha" });
  const same = person.samePerson();
  let now = "asha";
  person.readPersonBy(() => Promise.resolve(person.personIs({ id: now })));
  person.sessionEnded();
  await Promise.all([early(), same()]);
  now = "ben";
  await expect(same()).rejects.toThrow("Another person is signed in.");
  await expect(early()).rejects.toThrow("Another person is signed in.");
});

it("goes on when its own read is the first to say who is signed in", async () => {
  const same = person.samePerson();
  person.readPersonBy(() => Promise.resolve(person.personIs({ id: "asha" })));
  await same();
});

it("is for the first person known, also when another one signs in before its first call", async () => {
  const same = person.samePerson();
  person.personIs({ id: "asha" });
  person.personIs({ id: "ben" });
  await expect(same()).rejects.toThrow("Another person is signed in.");
  person.personIs(null);
  const unknown = person.samePerson();
  person.personIs({ id: "asha" });
  person.personIs({ id: "ben" });
  await expect(unknown()).rejects.toThrow("Another person is signed in.");
  // The first one is back.
  person.personIs({ id: "asha" });
  await Promise.all([same(), unknown()]);
});

it("does not call one that stopped", () => {
  let other = 0;
  person.onOtherPerson(() => other++)();
  person.personIs({ id: "asha" });
  person.personIs(null);
  expect([dropped, other]).toEqual([1, 0]);
});

it("hears of a sign-in and a sign-out in another tab, not of the same person there", async () => {
  const other = new BroadcastChannel("krishiv-person");
  const said: unknown[] = [];
  other.onmessage = ({ data }) => said.push(data);
  let heard = 0;
  const stop = person.onOtherTab(() => heard++);
  person.personIs({ id: "asha" });
  person.personIs({ id: "asha" });
  person.personIs(null);
  person.personIs({ id: "asha" });
  other.postMessage("asha");
  other.postMessage("ben");
  other.postMessage(null);
  await vi.waitFor(() => expect([heard, said]).toEqual([2, ["asha", "asha"]]));
  stop();
  other.postMessage("ben");
  await new Promise((done) => setTimeout(done, 20));
  expect(heard).toBe(2);
  other.close();
});
