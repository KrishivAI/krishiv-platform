// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The example pages of the shared parts: test builds only (scripts/parts.js). Like the console's own root layout.
import { pickLocale, setLocale } from "#lib/i18n/runtime.svelte.ts";

export const ssr = false;
export const prerender = false;

export async function load(): Promise<void> {
  await setLocale(pickLocale(navigator.languages));
}
