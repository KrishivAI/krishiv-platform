// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A server without the compute policy routes (`COMPUTE_POLICIES_SERVED` false) has no such page: a direct visit is the
// console's not-found page, and nothing asks for the policies.
import { error } from "@sveltejs/kit";
import { COMPUTE_POLICIES_SERVED } from "#lib/compute-policies/served.ts";

export function load(): void {
  if (!COMPUTE_POLICIES_SERVED) error(404);
}
