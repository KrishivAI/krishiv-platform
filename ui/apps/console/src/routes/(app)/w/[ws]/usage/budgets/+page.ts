// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The budgets stand on the Usage page; old links to their own list lead there.
import { redirect } from "@sveltejs/kit";
import { resolve } from "$app/paths";

export function load({ params }: { params: { ws: string } }): void {
  redirect(307, resolve("/(app)/w/[ws]/usage", { ws: params.ws }));
}
