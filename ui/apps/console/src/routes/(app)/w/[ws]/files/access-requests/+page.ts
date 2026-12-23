// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the request routes (`ACCESS_REQUESTS_SERVED`), a direct visit is the console's
// not-found page: the list never mounts, so nothing asks the unserved routes.
import { error } from "@sveltejs/kit";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";

export function load(): void {
  if (!ACCESS_REQUESTS_SERVED) error(404);
}
