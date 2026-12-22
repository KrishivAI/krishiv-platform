// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until Compare runs ships (`COMPARE_SHOWN`), a direct visit is the console's not-found page: the page never mounts.
import { error } from "@sveltejs/kit";
import { COMPARE_SHOWN } from "#lib/jobs/compare-shown.ts";

export function load(): void {
  if (!COMPARE_SHOWN) error(404);
}
