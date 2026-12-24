// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the secrets routes (`SECRETS_SERVED`), a direct visit is the console's
// not-found page: the page never mounts, so nothing asks the unserved `GET /w/{ws}/secrets` (PG2-g).
import { error } from "@sveltejs/kit";
import { SECRETS_SERVED } from "#lib/secrets/served.ts";

export function load(): void {
  if (!SECRETS_SERVED) error(404);
}
