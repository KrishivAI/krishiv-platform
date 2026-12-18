// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog pages' query keys, on their own so these pages load no other page's (`query.ts` has all of them).
export const catalogKeys = {
  // The catalog tree and explorer: roots are the subject types of catalog's events, so `object.created`
  // in a schema refreshes that schema's level without touching the others.
  catalogs: (ws: string) => ["w", ws, "catalog", "list"] as const,
  schemas: (ws: string, cat: string) => ["w", ws, "schema", "list", cat] as const,
  objects: (ws: string, sch: string) => ["w", ws, "object", "list", sch] as const,
  object: (ws: string, id: string) => ["w", ws, "object", "one", id] as const,
  // U1: a name in the address to its id (under `object`, so a rename or drop event reads it again), a catalog or
  // schema page's own read, a table's commits (`table.committed`), and Recently deleted (`object.dropped`,
  // `object.undropped`).
  lookup: (ws: string, name: string) => ["w", ws, "object", "lookup", name] as const,
  catalog: (ws: string, cat: string) => ["w", ws, "catalog", "one", cat] as const,
  schema: (ws: string, sch: string) => ["w", ws, "schema", "one", sch] as const,
  commits: (ws: string, id: string) => ["w", ws, "table", "commits", id] as const,
  dropped: (ws: string, filters: object) => ["w", ws, "object", "dropped", filters] as const,
  /** Every folder of a volume, for an upload that ends while another folder is open. */
  filesAll: (ws: string, vol: string) => ["w", ws, "volume", "files", vol] as const,
  files: (ws: string, vol: string, prefix: string) => ["w", ws, "volume", "files", vol, prefix] as const,
};
