// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";

import { currencyDecimals, moneyText } from "./money.ts";

describe("money", () => {
  it("uses the currency's own decimals, not a division by 100", () => {
    expect(currencyDecimals("EUR")).toBe(2);
    expect(currencyDecimals("JPY")).toBe(0);
    expect(moneyText(1234, "EUR", "en")).toBe("€12.34");
    expect(moneyText(1234, "JPY", "en")).toBe("¥1,234");
  });
});
