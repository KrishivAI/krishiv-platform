// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog pages' query keys, on their own so these pages load no other page's and no other page loads them.
export const catalogKeys = {
  // The catalog tree and explorer: roots are the subject types of catalog's events, so `object.created`
  // in a schema refreshes that schema's level without touching the others.
  catalogs: (ws: string) => ["w", ws, "catalog", "list"] as const,
  schemas: (ws: string, cat: string) => ["w", ws, "schema", "list", cat] as const,
  objects: (ws: string, sch: string) => ["w", ws, "object", "list", sch] as const,
  object: (ws: string, id: string) => ["w", ws, "object", "one", id] as const,
  // Under `object`, so a rename or drop anywhere in the workspace reads the open graph again.
  lineage: (ws: string, node: string, direction: string, depth: number, copies: boolean) =>
    ["w", ws, "object", "lineage", node, direction, depth, copies] as const,
  impact: (ws: string, node: string, change: string, column?: string) =>
    ["w", ws, "object", "impact", node, change, column ?? ""] as const,
  usedBy: (ws: string, node: string) => ["w", ws, "object", "used-by", node] as const,
  /** An object's grants, whoever they are for: the key and the answer of its Grants tab, so the two make one request. */
  grants: (ws: string, object: string) => ["w", ws, "grant", object, ""] as const,
  // U1: a name in the address to its id (under `object`, so a rename or drop event reads it again), a catalog or
  // schema page's own read, a table's commits (`table.committed`), and Recently deleted (`object.dropped`,
  // `object.undropped`).
  lookup: (ws: string, name: string, kind?: string) => ["w", ws, "object", "lookup", name, kind ?? ""] as const,
  /** The names that hold a text. Under `object` as the lookup is: a rename or a drop reads it again. */
  search: (ws: string, q: string) => ["w", ws, "object", "search", q] as const,
  /** What is certified or deprecated. Under `object`: a change of an object may be a change since it was certified. */
  certifications: (ws: string) => ["w", ws, "object", "certifications"] as const,
  catalog: (ws: string, cat: string) => ["w", ws, "catalog", "one", cat] as const,
  schema: (ws: string, sch: string) => ["w", ws, "schema", "one", sch] as const,
  // External databases: `connection` is the subject type of `connection.*`; a registered database's live lists sit
  // under its catalog, so a change of the catalog reads them again.
  connections: (ws: string) => ["w", ws, "connection", "list"] as const,
  connection: (ws: string, con: string) => ["w", ws, "connection", "one", con] as const,
  /** The kinds of connection the server knows, and what each one asks for. */
  connectors: (ws: string) => ["w", ws, "connector", "list"] as const,
  connectorManifest: (ws: string, kind: string) => ["w", ws, "connector", "one", kind] as const,
  connectionCapabilities: (ws: string, con: string) => ["w", ws, "connection", "one", con, "capabilities"] as const,
  connectionSessions: (ws: string, con: string) => ["w", ws, "connection", "one", con, "sessions"] as const,
  /** The replication slots of every connection: the route lists the workspace's. */
  slots: (ws: string) => ["w", ws, "connection", "slots"] as const,
  foreign: (ws: string, cat: string, ...parts: string[]) => ["w", ws, "catalog", "foreign", cat, ...parts] as const,
  // `branch` is the subject type of `branch.created` and `branch.discarded`. A table's list is under the same root.
  branchAll: (ws: string) => ["w", ws, "branch"] as const,
  branches: (ws: string, table?: string) => ["w", ws, "branch", "list", table ?? ""] as const,
  commits: (ws: string, id: string) => ["w", ws, "table", "commits", id] as const,
  /** These two are under the same root as the commits: a commit changes them all. */
  stats: (ws: string, id: string) => ["w", ws, "table", "stats", id] as const,
  health: (ws: string, id: string) => ["w", ws, "table", "health", id] as const,
  dropped: (ws: string, filters: object) => ["w", ws, "object", "dropped", filters] as const,
  /**
   * The volumes the Files page found. Not under `object`: every change of any object would walk all schemas again.
   */
  places: (ws: string) => ["w", ws, "volume", "places"] as const,
  /** The tables a file's rows can go into, found as the places are. */
  tables: (ws: string) => ["w", ws, "volume", "tables"] as const,
  /** The schemas a new volume can go in. */
  rooms: (ws: string) => ["w", ws, "volume", "rooms"] as const,
  /** Every folder of a volume, for an upload that ends while another folder is open. */
  filesAll: (ws: string, vol: string) => ["w", ws, "volume", "files", vol] as const,
  files: (ws: string, vol: string, prefix: string) => ["w", ws, "volume", "files", vol, prefix] as const,
  /** A load of a file into a table (or its preview), and the preview's rows. No event names them. */
  tableLoad: (ws: string, op: string) => ["w", ws, "table-load", op] as const,
  tableLoadPreview: (ws: string, op: string) => ["w", ws, "table-load", op, "preview"] as const,
  /** A file's versions, or the files deleted at its path: read again with the folders. No prefix has this shape. */
  fileVersions: (ws: string, vol: string, path: string, which: "live" | "deleted") =>
    ["w", ws, "volume", "files", vol, "versions", path, which] as const,
};
