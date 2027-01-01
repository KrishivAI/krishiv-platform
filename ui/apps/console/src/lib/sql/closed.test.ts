// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { personIs } from "#lib/person.ts";
import { whileOpen } from "./closed.ts";

it("lets a request go while the window is open, and none from the moment it is not", async () => {
  let open = true;
  const check = whileOpen(() => open);
  await expect(check()).resolves.toBeUndefined();
  const asked = check();
  open = false;
  await expect(asked).rejects.toThrow("The window was closed.");
  const because = new Error("taken");
  await expect(check(because)).rejects.toBe(because);
});

it("sends nothing for somebody who signed in between the click and the first request", async () => {
  personIs({ id: "usr_asha" });
  const check = whileOpen(() => true);
  // While the workspace is looked up.
  personIs({ id: "usr_ben" });
  await expect(check()).rejects.toThrow("The session ended.");
  await expect(whileOpen(() => true)()).resolves.toBeUndefined();
});
