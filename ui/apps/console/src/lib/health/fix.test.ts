// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { fixPieces } from "./fix.ts";

it("the server's advice marks its commands, and an odd backtick is text", () => {
  expect(fixPieces("run `platformd migrate`")).toEqual([
    { text: "run ", code: false },
    { text: "platformd migrate", code: true },
  ]);
  expect(fixPieces("a ` b")).toEqual([{ text: "a ` b", code: false }]);
});
