// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the compute policy routes (`COMPUTE_POLICIES_SERVED`), a direct visit is the
// console's not-found page: the page never mounts, so nothing asks for the unserved policies.
import { error } from "@sveltejs/kit";
import { COMPUTE_POLICIES_SERVED } from "#lib/compute-policies/served.ts";

export function load(): void {
  if (!COMPUTE_POLICIES_SERVED) error(404);
}
