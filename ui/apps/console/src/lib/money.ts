// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A cost arrives as a whole number of a currency's smallest unit.

/** How many decimals a currency has: 2 for EUR, 0 for JPY. */
export function currencyDecimals(currency: string): number {
  return new Intl.NumberFormat("en", { style: "currency", currency }).resolvedOptions().maximumFractionDigits ?? 2;
}

/** A cost in its currency, as the reader's language writes money. */
export function moneyText(minor: number, currency: string, locale?: string): string {
  return new Intl.NumberFormat(locale, { style: "currency", currency }).format(
    minor / 10 ** currencyDecimals(currency),
  );
}
