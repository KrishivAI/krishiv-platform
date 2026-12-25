// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether the person may certify data in the workspace: who may write the tag the workspace keeps for it. Asked before
// the action is offered, because every refused attempt goes into the audit log.
import { api, body } from "#lib/api/client.ts";

const TAG = "krishiv.certification";

/** The id of the tag that certifying needs. The list holds only tags the person may use. */
async function tagId(ws: string): Promise<string | undefined> {
  let token: string | undefined;
  do {
    const page = body(
      await api.GET("/api/v1/w/{ws}/tags", { params: { path: { ws }, query: { page_size: 100, page_token: token } } }),
    );
    const tag = page.items.find((t) => t.key === TAG);
    if (tag) return tag.id;
    token = page.next_page_token ?? undefined;
  } while (token !== undefined);
  return undefined;
}

/** Whether the person may certify. An answer that did not come is a no: the action is then not offered. */
export const certifiesQuery = (ws: string) => ({
  queryKey: ["w", ws, "certifies"] as const,
  queryFn: async (): Promise<boolean> => {
    const id = await tagId(ws);
    if (id === undefined) return false;
    const answer = body(
      await api.POST("/api/v1/w/{ws}/access:explain", {
        params: { path: { ws } },
        body: { verb: "WRITE", object: `tag/${id}` },
      }),
    );
    return answer.allowed;
  },
  staleTime: 5 * 60_000,
  retry: false,
});
