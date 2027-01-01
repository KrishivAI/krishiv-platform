// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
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
