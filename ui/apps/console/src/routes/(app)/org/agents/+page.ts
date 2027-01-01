// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// AI agents are in the list of service accounts; old links to their own list lead there.
import { redirect } from "@sveltejs/kit";
import { resolve } from "$app/paths";

export function load(): void {
  redirect(307, resolve("/(app)/org/service-principals"));
}
