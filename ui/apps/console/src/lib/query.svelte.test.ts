// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { render, screen } from "@testing-library/svelte";
import { expect, test } from "vitest";
import LateRead from "./test/LateRead.svelte";

test("a read that failed before the page looked at its state shows as failed, not as loading", async () => {
  let answer: (title: string) => void = () => {};
  const first = () => new Promise<string>((done) => (answer = done));
  const second = () => Promise.reject(new Error("gone"));
  render(LateRead, { first, second });
  // The second read fails while the page still waits for the first.
  await new Promise((done) => setTimeout(done, 50));
  expect(screen.getByText("Waiting")).toBeTruthy();
  answer("A title");
  expect(await screen.findByText("Failed")).toBeTruthy();
});
