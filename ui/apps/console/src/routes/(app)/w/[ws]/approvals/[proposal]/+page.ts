// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Not found until the server can decide on a proposal (`approvals/served.ts`).
import { error } from "@sveltejs/kit";
import { APPROVALS_SERVED } from "#lib/approvals/served.ts";

export function load(): void {
  if (!APPROVALS_SERVED) error(404);
}
