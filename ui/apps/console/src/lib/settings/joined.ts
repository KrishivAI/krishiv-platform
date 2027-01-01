// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Parts of a line as one list.
import { locale } from "#lib/i18n/runtime.svelte.ts";

/** The parts that say something, as one list: "3 people, 1 asks for access". */
export const joined = (parts: readonly string[]): string =>
  new Intl.ListFormat(locale(), { type: "unit", style: "short" }).format(parts.filter(Boolean));
