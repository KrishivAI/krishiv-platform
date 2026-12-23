// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the drift route (`DRIFT_SERVED`), a direct visit is the console's not-found
// page: the page never mounts, so nothing asks the unserved route.
import { error } from "@sveltejs/kit";
import { DRIFT_SERVED } from "#lib/projects/served.ts";

export function load(): void {
  if (!DRIFT_SERVED) error(404);
}
