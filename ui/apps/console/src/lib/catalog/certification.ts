// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether an object is certified or deprecated. The API answers with one list for the workspace, only of what the
// person may see, so the badge in the head and the note on Overview read it once between them.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "./keys.ts";

export type Certification = components["schemas"]["Certification"];

/** The kinds that can be certified. */
export const CERTIFIABLE: readonly string[] = ["table", "view", "materialized_view", "streaming_table"];

/** Every certification of the workspace. One page holds as many as the server looks through. */
export const certificationsQuery = (ws: string) => ({
  queryKey: keys.certifications(ws),
  queryFn: async (): Promise<Certification[]> => {
    const all: Certification[] = [];
    let token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/certifications", {
          params: { path: { ws }, query: { page_size: 1000, page_token: token } },
        }),
      );
      all.push(...page.items);
      token = page.next_page_token ?? undefined;
    } while (token !== undefined);
    return all;
  },
  // Where it cannot be read, nothing is said about the object.
  retry: false,
});

export type Mark = "certified" | "changed" | "deprecated";

/** What to say of an object, and nothing for a state that this console does not know. */
export function markOf(c: Pick<Certification, "status" | "changed_since"> | undefined): Mark | undefined {
  if (c?.status === "deprecated") return "deprecated";
  if (c?.status === "certified") return c.changed_since ? "changed" : "certified";
  return undefined;
}

/** The id in `<kind>/<id>`. */
export const idIn = (object: string): string => object.slice(object.indexOf("/") + 1);
