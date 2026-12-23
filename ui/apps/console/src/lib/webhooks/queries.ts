// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Webhooks page's calls. A create carries an idempotency key, but its answer holds the signing secret, so the
// server does not keep it: a repeat after the first create finished is a `409` for the name.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { CreatedWebhook, NewWebhook, Webhook, WebhookChange } from "./model.ts";

const PAGE = 100;

/** Under `webhook`, the subject of the `webhook.*` topics the page watches, so the frame's poll reads it again. */
export const webhooksKey = (ws: string) => ["w", ws, "webhook", "list"] as const;
const next = (last: { next_page_token?: string }) => last.next_page_token;
const first = undefined as string | undefined;

export const webhooksQuery = (ws: string) => ({
  queryKey: webhooksKey(ws),
  initialPageParam: first,
  getNextPageParam: next,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/webhooks", {
        params: { path: { ws }, query: { page_size: String(PAGE), page_token: pageParam } },
      }),
    ),
});

export const deliveriesQuery = (ws: string, webhook: string) => ({
  queryKey: ["w", ws, "webhook", "deliveries", webhook] as const,
  initialPageParam: first,
  getNextPageParam: next,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/webhooks/{webhook}/deliveries", {
        params: { path: { ws, webhook }, query: { page_size: "50", page_token: pageParam } },
      }),
    ),
});

export async function createWebhook(ws: string, webhook: NewWebhook): Promise<CreatedWebhook> {
  return body(await api.POST("/api/v1/w/{ws}/webhooks", { params: { path: { ws } }, body: webhook }));
}

type At = Pick<Webhook, "id" | "version">;

export async function changeWebhook(ws: string, w: At, change: WebhookChange): Promise<Webhook> {
  return body(
    await api.PATCH("/api/v1/w/{ws}/webhooks/{webhook}", {
      params: { path: { ws, webhook: w.id }, header: ifMatch(w.version) },
      body: change,
    }),
  );
}

export async function deleteWebhook(ws: string, w: At): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/webhooks/{webhook}", {
    params: { path: { ws, webhook: w.id }, header: ifMatch(w.version) },
  });
}
