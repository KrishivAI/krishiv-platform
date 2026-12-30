// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The calls of the Tags page and of one tag's page.
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { TagAssignment, TagAssignmentBody, Target } from "./assign.ts";
import type { NewTag, Tag, TagPatch } from "./model.ts";
import type { NewTagPolicy, TagPolicy } from "./policies.ts";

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

export async function readTag(ws: string, tag: string): Promise<Tag> {
  return body(await api.GET("/api/v1/w/{ws}/tags/{tag}", { params: { path: { ws, tag } } }));
}

/** Changes the tag as `now` has it; one that changed since is refused with a 412. */
export async function changeTag(ws: string, now: Tag, change: TagPatch): Promise<Tag> {
  return body(
    await api.PATCH("/api/v1/w/{ws}/tags/{tag}", {
      params: { path: { ws, tag: now.id }, header: ifMatch(now.version) },
      body: change,
    }),
  );
}

export async function deleteTag(ws: string, tag: string): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/tags/{tag}", { params: { path: { ws, tag } } });
}

const tagKey = (ws: string, tag: string) => ["w", ws, "tag", "one", tag] as const;
const assignmentsKey = (ws: string, tag: string) => ["w", ws, "tag", "assignments", tag] as const;

/** What one tag's page shows. */
export const tagPageKeys = (ws: string, tag: string) => [tagKey(ws, tag), assignmentsKey(ws, tag)];

export const tagQuery = (ws: string, tag: string) => ({
  queryKey: tagKey(ws, tag),
  queryFn: () => readTag(ws, tag),
});

export const assignmentsQuery = (ws: string, tag: string) => ({
  queryKey: assignmentsKey(ws, tag),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string }) => last.next_page_token,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/tags/{tag}/assignments", {
        params: { path: { ws, tag }, query: { page_size: PAGE, page_token: pageParam } },
      }),
    ),
});

const place = (ws: string, tag: string, on: Target) => ({ ws, type: on.kind, id: on.id, tag });

/** Puts the tag on an object or a column; one that has it gets the new value. */
export async function assignTag(
  ws: string,
  tag: string,
  on: Target,
  assignment: TagAssignmentBody,
): Promise<TagAssignment> {
  return body(
    await api.PUT("/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}", {
      params: { path: place(ws, tag, on) },
      body: assignment,
    }),
  );
}

export async function unassignTag(ws: string, tag: string, on: Target, column?: string): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/objects/{type}/{id}/tags/{tag}", {
    params: { path: place(ws, tag, on), query: { column } },
  });
}

/** Under `policy`, the subject of the `policy.*` topics the section watches. */
export const policiesKey = (ws: string, tag: string) => ["w", ws, "policy", tag] as const;

export const policiesQuery = (ws: string, tag: string) => ({
  queryKey: policiesKey(ws, tag),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string }) => last.next_page_token,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/tags/{tag}/policies", {
        params: { path: { ws, tag }, query: { page_size: PAGE, page_token: pageParam } },
      }),
    ),
});

export async function createPolicy(ws: string, tag: string, policy: NewTagPolicy): Promise<TagPolicy> {
  return body(await api.POST("/api/v1/w/{ws}/tags/{tag}/policies", { params: { path: { ws, tag } }, body: policy }));
}

export async function deletePolicy(ws: string, tag: string, id: string): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/tags/{tag}/policies/{id}", { params: { path: { ws, tag, id } } });
}
