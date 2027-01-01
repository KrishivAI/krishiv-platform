// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The time zones a schedule can be in, by today's names.
import { timeZone } from "#lib/i18n/runtime.svelte.ts";

/** ICU's legacy names that a browser lists in `Intl.supportedValuesOf("timeZone")`, by today's IANA name (tzdata
 * `backward`): a person in India looks for Asia/Kolkata, not Asia/Calcutta. The server takes either. */
const ZONE_NAMES: Record<string, string> = {
  "Africa/Asmera": "Africa/Asmara",
  "America/Buenos_Aires": "America/Argentina/Buenos_Aires",
  "America/Catamarca": "America/Argentina/Catamarca",
  "America/Coral_Harbour": "America/Atikokan",
  "America/Cordoba": "America/Argentina/Cordoba",
  "America/Godthab": "America/Nuuk",
  "America/Indianapolis": "America/Indiana/Indianapolis",
  "America/Jujuy": "America/Argentina/Jujuy",
  "America/Louisville": "America/Kentucky/Louisville",
  "America/Mendoza": "America/Argentina/Mendoza",
  "Asia/Calcutta": "Asia/Kolkata",
  "Asia/Katmandu": "Asia/Kathmandu",
  "Asia/Rangoon": "Asia/Yangon",
  "Asia/Saigon": "Asia/Ho_Chi_Minh",
  "Atlantic/Faeroe": "Atlantic/Faroe",
  "Europe/Kiev": "Europe/Kyiv",
  "Pacific/Enderbury": "Pacific/Kanton",
  "Pacific/Ponape": "Pacific/Pohnpei",
  "Pacific/Truk": "Pacific/Chuuk",
};

/** A zone by its IANA name of today. */
export function zoneName(zone: string): string {
  return ZONE_NAMES[zone] ?? zone;
}

/** The person's own zone, as the console shows its dates: the profile's, else the browser's. */
export function ownZone(): string {
  return zoneName(timeZone() ?? (Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"));
}

/** The zones to choose from: the browser's, by today's names, sorted, with UTC first and `keep` (a saved schedule's
 * zone, which this browser may not list) in. */
export function zoneChoices(browser: readonly string[], keep: readonly string[] = []): string[] {
  const names = new Set([...browser.map(zoneName), ...keep]);
  names.delete("UTC");
  return ["UTC", ...[...names].sort()];
}
