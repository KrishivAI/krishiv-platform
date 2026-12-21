// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Tags page's calls.
import { api, body } from "#lib/api/client.ts";
import type { NewTag, Tag, TagPatch } from "./model.ts";

const PAGE = 100;

/** Under `tag`, the subject of the `tag.*` topics the page watches, so the frame's poll reads it again. */
export const tagsKey = (ws: string) => ["w", ws, "tag", "list"] as const;

export const tagsQuery = (ws: string) => ({
  queryKey: tagsKey(ws),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string }) => last.next_page_token,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/tags", {
        params: { path: { ws }, query: { page_size: PAGE, page_token: pageParam } },
      }),
    ),
});

export async function createTag(ws: string, tag: NewTag): Promise<Tag> {
  return body(await api.POST("/api/v1/w/{ws}/tags", { params: { path: { ws } }, body: tag }));
}

export async function changeTag(ws: string, tag: string, change: TagPatch): Promise<Tag> {
  return body(await api.PATCH("/api/v1/w/{ws}/tags/{tag}", { params: { path: { ws, tag } }, body: change }));
}

export async function deleteTag(ws: string, tag: string): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/tags/{tag}", { params: { path: { ws, tag } } });
}
