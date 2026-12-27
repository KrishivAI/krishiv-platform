// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the present month is expected to cost. Only an admin of the workspace may read it.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { currencyDecimals, moneyText } from "#lib/money.ts";
import { usageKeys } from "./keys.ts";

export type UsageForecast = components["schemas"]["UsageForecast"];

export const forecastQuery = (ws: string) => ({
  queryKey: usageKeys.forecast(ws),
  queryFn: async (): Promise<UsageForecast> =>
    body(await api.GET("/api/v1/w/{ws}/usage/forecast", { params: { path: { ws } } })),
});

/** An expected cost: no cents from 10 of the currency up, because it is no exact figure. */
export function aboutMoney(minor: number, currency: string, locale?: string): string {
  const whole = minor / 10 ** currencyDecimals(currency);
  if (whole < 10) return moneyText(minor, currency, locale);
  return new Intl.NumberFormat(locale, { style: "currency", currency, maximumFractionDigits: 0 }).format(whole);
}
