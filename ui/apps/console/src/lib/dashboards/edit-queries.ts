// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dashboard editor's calls: create, save with the version it was read at, and the saved queries to choose from.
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

/** A dashboard's creation that has no answer yet: how many names were taken before this one, its key, the compute it
 * was sent with (the same key with another compute would be another request), and whether it may have been made. */
export type Try = { n: number; key: string; compute: string | null; unsure?: boolean };

/** The server refused it, so nothing was made. A 409 may be of the same request, still running under its key. */
const refused = (error: unknown) =>
  error instanceof ApiError && error.status >= 400 && error.status < 500 && ![408, 409].includes(error.status);

/** Creates an empty dashboard from its title. The server also wants a name of its own kind: where the one made from
 * the title is taken, the next one is tried; a title without a Latin letter gives the same name as every other such one,
 * so counting on would end somewhere. `held` keeps the last try of each title until it is answered: when no answer
 * came, the dashboard may have been made, and the same try again then gets that one and not a second. The names before
 * it are not tried again: one that is free by then would make a second. `same` is asked before each name and throws when
 * another person has signed in: the next name would be made as that person. */
export async function createNamed(
  ws: string,
  title: string,
  held: Map<string, Try>,
  compute: string | null = null,
  same: () => Promise<void> = () => Promise.resolve(),
): Promise<DashboardObject> {
  const base = nameOf(title) || "dashboard";
  const of = JSON.stringify([ws, title]);
  let last = held.get(of) ?? { n: 1, key: crypto.randomUUID(), compute };
  for (;;) {
    await same();
    held.set(of, last);
    const { n, key } = last;
    const on = last.compute === null ? {} : { compute: last.compute };
    // The end is taken from the key, so the same try has the same name.
    const end = n === 1 ? "" : `_${n <= NUMBERED ? n : key.slice(0, 8)}`;
    const name = base.slice(0, MAX_NAME - end.length).replace(/_+$/, "") + end;
    try {
      const made = await createDashboard(ws, name, { ...blankDocument(title), ...on }, key);
      held.delete(of);
      return made;
    } catch (error) {
      if (!nameTaken(error)) {
        // Once one sending had no answer, a later refusal does not say that it made nothing.
        if (!refused(error)) last.unsure = true;
        else if (!last.unsure) held.delete(of);
        throw error;
      }
      // It is known now that this try made nothing: after the last one the names begin again.
      held.delete(of);
      if (n >= TRIES) throw error;
      last = { n: n + 1, key: crypto.randomUUID(), compute };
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
