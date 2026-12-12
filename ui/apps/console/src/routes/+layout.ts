// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The console runs only in the browser and nothing is prerendered. The locale comes from the browser until the
// person's setting (`me/settings`) exists; a load function returns no data of its own.
import { pickLocale, setLocale } from "#lib/i18n/runtime.svelte.ts";

export const ssr = false;
export const prerender = false;

export async function load(): Promise<void> {
  await setLocale(pickLocale(navigator.languages));
}
