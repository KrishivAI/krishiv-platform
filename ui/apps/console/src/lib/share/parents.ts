// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The schema and the catalog that hold an object: their names for access that comes from them, and which of them
// somebody cannot open, so that a share of the object alone gives nothing.
import type { QueryClient } from "@tanstack/svelte-query";
import { ended } from "#lib/access/ends.ts";
import { managesQuery } from "#lib/access/manages.ts";
import { grantsQuery } from "#lib/access/objects.ts";
import { addressName } from "#lib/catalog/address.ts";
import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
import { shareKeys } from "./keys.ts";
import { inCatalog } from "./words.ts";

export type Parent = { object: string; kind: string; name: string };

/** The visible parents of a catalog object, nearest first; one the caller cannot read is left out. */
export const parentsQuery = (client: QueryClient, ws: string, kind: string, name: string) => ({
  queryKey: shareKeys.parents(ws, name),
  queryFn: async (): Promise<Parent[]> => {
    const parts = nameParts(name);
    const above = parts.slice(1).map((_, i) => parts.slice(0, parts.length - 1 - i));
    const found = await Promise.allSettled(
      above.map((p) => client.fetchQuery(lookupQuery(ws, addressName(p) ?? "", p.length === 2 ? "schema" : undefined))),
    );
    return found.flatMap((f) => {
      const item = f.status === "fulfilled" ? f.value.items[0] : undefined;
      return item ? [{ object: `${item.kind}/${item.id}`, kind: item.kind, name: item.full_name }] : [];
    });
  },
  enabled: inCatalog(kind),
});

/** The parents the caller manages and `grantee` holds nothing on that opens them: those the caller can share too. */
export const missingQuery = (
  client: QueryClient,
  ws: string,
  object: string,
  grantee: string,
  parents: readonly Parent[] | undefined,
) => ({
  queryKey: shareKeys.missing(ws, object, grantee),
  queryFn: async (): Promise<Parent[]> => {
    const now = Date.now();
    const closed = await Promise.all(
      (parents ?? []).map(async (p) => {
        if (!(await client.fetchQuery(managesQuery(ws, p.object)))) return false;
        const { items } = await client.fetchQuery({ ...grantsQuery(ws, p.object, grantee), staleTime: 0 });
        return !items.some((g) => ["USE", "MANAGE"].includes(g.verb) && !ended(g.expires_at, now));
      }),
    );
    return (parents ?? []).filter((_, i) => closed[i]);
  },
  enabled: parents !== undefined,
});
