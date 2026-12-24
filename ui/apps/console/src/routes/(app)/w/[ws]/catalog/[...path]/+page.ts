// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Until this release's server answers the table load routes (`TABLE_LOADS_SERVED`), Table from a file is the console's
// not-found page: it never mounts, so nothing asks the unserved routes.
import { error } from "@sveltejs/kit";
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";

export function load({ params }: { params: { path: string } }): void {
  if (!TABLE_LOADS_SERVED && params.path === "__new-table") error(404);
}
