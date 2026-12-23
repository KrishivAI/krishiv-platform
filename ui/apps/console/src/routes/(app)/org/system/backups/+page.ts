// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release has the backup routes and the restore command (`BACKUPS_SERVED`), the page is the console's
// not-found page: it never mounts, so nothing asks the unserved routes.
import { error } from "@sveltejs/kit";
import { BACKUPS_SERVED } from "#lib/org/served.ts";

export function load(): void {
  if (!BACKUPS_SERVED) error(404);
}
