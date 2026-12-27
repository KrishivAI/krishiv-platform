// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Access requests moved to the Access requests tab of the Access page. Until this release's server answers the request routes
// (`ACCESS_REQUESTS_SERVED`), a direct visit is the console's not-found page.
import { error, redirect } from "@sveltejs/kit";
import { resolve } from "$app/paths";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";

export function load({ params }: { params: { ws: string } }): void {
  if (!ACCESS_REQUESTS_SERVED) error(404);
  redirect(307, `${resolve("/(app)/w/[ws]/access", { ws: params.ws })}?tab=requests`);
}
