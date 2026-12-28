// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The reads behind the number at the menu's Access entry.
import { api, body } from "#lib/api/client.ts";
import { pageWaits } from "#lib/requests/list.ts";

export async function proposalsWaiting(ws: string): Promise<number> {
  const { items } = body(
    await api.GET("/api/v1/w/{ws}/proposals", { params: { path: { ws }, query: { page_size: 100 } } }),
  );
  const now = Date.now();
  return items.filter((p) => p.state === "open" && Date.parse(p.expires_at) > now).length;
}

export const requestsWaiting = async (ws: string, me: string) =>
  pageWaits(body(await api.GET("/api/v1/w/{ws}/access-requests", { params: { path: { ws }, query: {} } })), me);
