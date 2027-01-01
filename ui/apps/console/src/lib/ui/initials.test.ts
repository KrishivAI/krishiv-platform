// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { initialsOf } from "./initials.ts";

it("takes the first letters of the first two names, and keeps a letter outside the basic plane whole", () => {
  expect(["Anna Ruiz", "  mira  ", "Jan van Dam", "", "𝒜da"].map(initialsOf)).toEqual(["AR", "M", "JV", "", "𝒜"]);
});
