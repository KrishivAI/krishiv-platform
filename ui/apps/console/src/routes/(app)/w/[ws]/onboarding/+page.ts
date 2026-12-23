// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release has the guided setup (`ONBOARDING_SERVED`), the page is the console's not-found page: it never
// mounts, so nothing asks the unserved routes.
import { error } from "@sveltejs/kit";
import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";

export function load(): void {
  if (!ONBOARDING_SERVED) error(404);
}
