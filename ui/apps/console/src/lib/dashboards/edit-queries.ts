// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dashboard editor's calls: create, save with the version it was read at, and the saved queries its panels and
// filters name.
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components, paths } from "#lib/api/schema.gen.ts";
import type { DashboardObject } from "./document.ts";
import { blankDocument, nameOf, type Raw } from "./edit.ts";

type Schemas = components["schemas"];
export type SavedQuerySummary = Schemas["ObjectSummary"];

type Sent = paths["/api/v1/w/{ws}/dashboards"]["post"]["requestBody"]["content"]["application/json"]["document"];

/** The editor keeps the document as it was read, fields it does not know included, so that a save loses nothing. */
const sent = (doc: Raw) => doc as unknown as Sent;

export const createDashboard = async (ws: string, name: string, doc: Raw, key?: string): Promise<DashboardObject> =>
  body(
    await api.POST("/api/v1/w/{ws}/dashboards", {
      params: { path: { ws } },
      body: { name, document: sent(doc) },
      ...(key === undefined ? {} : { headers: { "Idempotency-Key": key } }),
    }),
  );

/** A 409 says it too of a request that still runs under its key: that one is asked for again, not passed over. */
const nameTaken = (error: unknown) => error instanceof ApiError && error.errorClass === "KRISHIV_OBJECT_NAME_TAKEN";

/** How many numbered names are tried for a new dashboard; the names after those end in chance, not in a number. */
const NUMBERED = 5;
/** How many names are tried before the server's refusal is shown. */
const TRIES = 8;
/** The server's longest name. */
const MAX_NAME = 64;

/** Creates an empty dashboard from its title. The server also wants a name of its own kind: where the one made from
 * the title is taken, the next one is tried; a title without a Latin letter gives the same name as every other such one,
 * so counting on would end somewhere. `held` keeps each try's name and key until one succeeds: when no answer came, the
 * dashboard may have been made, and the same try again then gets that one and not a second. */
export async function createNamed(ws: string, title: string, held: Map<string, string>): Promise<DashboardObject> {
  const base = nameOf(title) || "dashboard";
  for (let n = 1; ; n += 1) {
    const of = JSON.stringify([ws, title, n]);
    const key = held.get(of) ?? crypto.randomUUID();
    held.set(of, key);
    // The end is taken from the key, so the same try has the same name.
    const end = n === 1 ? "" : `_${n <= NUMBERED ? n : key.slice(0, 8)}`;
    const name = base.slice(0, MAX_NAME - end.length).replace(/_+$/, "") + end;
    try {
      const made = await createDashboard(ws, name, blankDocument(title), key);
      held.clear();
      return made;
    } catch (error) {
      if (n >= TRIES || !nameTaken(error)) throw error;
    }
  }
}

/** Saves the whole document; refused with 412 when somebody saved after `version`. */
export const saveDashboard = async (
  ws: string,
  dashboard: string,
  version: number,
  doc: Raw,
): Promise<DashboardObject> =>
  body(
    await api.PATCH("/api/v1/w/{ws}/dashboards/{dashboard}", {
      params: { path: { ws, dashboard }, header: ifMatch(version) },
      body: { document: sent(doc) },
    }),
  );

const PAGE = 1_000;
const MOST_PAGES = 5;

/** Saved queries to choose from, by title. A workspace with more than five thousand shows the first ones. */
export const savedQueriesQuery = (ws: string) => ({
  queryKey: ["w", ws, "saved-query", "choices"] as const,
  queryFn: async (): Promise<SavedQuerySummary[]> => {
    const held: SavedQuerySummary[] = [];
    let token: string | undefined;
    for (let i = 0; i < MOST_PAGES; i += 1) {
      const page = body(
        await api.GET("/api/v1/w/{ws}/saved-queries", {
          params: { path: { ws }, query: { page_size: PAGE, ...(token ? { page_token: token } : {}) } },
        }),
      );
      held.push(...page.items);
      token = page.next_page_token ?? undefined;
      if (!token) break;
    }
    return held.sort((a, b) => (a.title || a.name).localeCompare(b.title || b.name));
  },
});

/** One saved query by its name, which is what a document holds. The server reads one by its id, so the id is asked
 * for first. */
export const savedQueryQuery = (ws: string, name: string) => ({
  queryKey: ["w", ws, "saved-query", "one", name] as const,
  queryFn: async (): Promise<Schemas["SavedQueryObject"]> => {
    const { items } = body(
      await api.GET("/api/v1/w/{ws}/saved-queries", { params: { path: { ws }, query: { name, page_size: 1 } } }),
    );
    const id = items.find((q) => q.name === name)?.id;
    if (id === undefined) throw new ApiError(404, undefined);
    return body(
      await api.GET("/api/v1/w/{ws}/saved-queries/{saved_query}", { params: { path: { ws, saved_query: id } } }),
    );
  },
  staleTime: 60_000,
});

/** The text of a saved query. */
export const sqlOf = (q: Schemas["SavedQueryObject"]): string => {
  const { sql } = q.document as Raw;
  return typeof sql === "string" ? sql : "";
};
