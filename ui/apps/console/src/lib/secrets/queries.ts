// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Secrets page's calls. A new or replaced value goes out once and is never repeated by itself: neither call
// carries an idempotency key (see `client.ts`), so a repeat could be a second replace.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { Secret, SecretCreate, SecretRotate } from "./model.ts";

const PAGE = 100;

/** Under `object`, the subject type of `secret.*` events' securables, so another tab's change reads it again. */
export const secretsKey = (ws: string) => ["w", ws, "object", "secrets"] as const;

export const secretsQuery = (ws: string) => ({
  queryKey: secretsKey(ws),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string }) => last.next_page_token,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/secrets", {
        params: { path: { ws }, query: { page_size: String(PAGE), page_token: pageParam } },
      }),
    ),
});

export async function createSecret(ws: string, secret: SecretCreate): Promise<Secret> {
  return body(await api.POST("/api/v1/w/{ws}/secrets", { params: { path: { ws } }, body: secret }));
}

export async function replaceValue(ws: string, id: string, change: SecretRotate): Promise<Secret> {
  return body(await api.POST("/api/v1/w/{ws}/secrets/{id}:rotate", { params: { path: { ws, id } }, body: change }));
}

export async function saveComment(ws: string, s: Pick<Secret, "id" | "version">, comment: string): Promise<Secret> {
  return body(
    await api.PATCH("/api/v1/w/{ws}/secrets/{id}", {
      params: { path: { ws, id: s.id }, header: ifMatch(s.version) },
      body: { comment: comment.trim() === "" ? null : comment.trim() },
    }),
  );
}

export async function deleteSecret(ws: string, s: Pick<Secret, "id" | "version">): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/objects/{id}", {
    params: { path: { ws, id: s.id }, header: ifMatch(s.version) },
  });
}
