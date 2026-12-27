// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { aboutMoney } from "./forecast.ts";

test("an expected cost has no cents, unless it is small", () => {
  expect(aboutMoney(42_049, "EUR", "en")).toBe("€420");
  expect(aboutMoney(1_000, "EUR", "en")).toBe("€10");
  expect(aboutMoney(999, "EUR", "en")).toBe("€9.99");
  expect(aboutMoney(0, "EUR", "en")).toBe("€0.00");
});

test("a currency with no smaller unit is not divided", () => {
  expect(aboutMoney(42_049, "JPY", "en")).toBe("¥42,049");
  expect(aboutMoney(7, "JPY", "en")).toBe("¥7");
});
