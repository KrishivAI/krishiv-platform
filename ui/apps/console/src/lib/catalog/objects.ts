// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Catalog explorer's object pages and Recently deleted (UNDROP). The address holds names (`/w/{ws}/catalog/{cat}/{sch}/{obj}`), the API takes ids: a page reads the lookup
// first, then the object by id. Shapes marked "not yet in openapi.json" in
// api/openapi.stub.json are drafts until platformd serves them.
import { api, body, ifMatch, type ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";

export type LookupAnswer = components["schemas"]["LookupAnswer"];
export type LookupItem = components["schemas"]["LookupItem"];
export type CommitItem = components["schemas"]["CommitItem"];
export type UndropAnswer = components["schemas"]["UndropAnswer"];
export type PurgeAnswer = components["schemas"]["PurgeAnswer"];
export type DroppedObject = components["schemas"]["DroppedObject"];
export type DroppedList = components["schemas"]["DroppedList"];

type Page<T> = { items: T[]; next_page_token?: string | null };
const next = <T>(last: Page<T>) => last.next_page_token ?? undefined;

/**
 * The console's own pages under `/w/{ws}/catalog/` start with this (`__deleted`, `__new-table`): the catalog reserves
 * `__` at every level, so no name a person can create is taken.
 */
export const PAGE_PREFIX = "__";

/**
 * The address segments after `/catalog/` as a dotted name for the lookup, each part quoted as SQL quotes it;
 * undefined for the explorer's root, a console page (`__...`) or more than three parts.
 */
export function addressName(segments: readonly string[]): string | undefined {
  if (segments.length === 0 || segments.length > 3) return undefined;
  if ((segments[0] ?? "").startsWith(PAGE_PREFIX)) return undefined;
  if (segments.some((s) => s === "")) return undefined;
  return segments.map((s) => (/^[A-Za-z_][A-Za-z0-9_]*$/.test(s) ? s : "`" + s.replaceAll("`", "``") + "`")).join(".");
}

/**
 * The name parts in a page's address, `/w/{ws}/catalog/{part}[/{part}…]`, each decoded on its own: a name may hold a
 * `/` (`%2F`), which the router's rest parameter decodes before anyone can split it. The Files page writes a volume's
 * name the same way under `/files/`.
 */
export function addressParts(pathname: string, under: "catalog" | "files" = "catalog"): string[] {
  const [, at, rest = ""] = /\/w\/[^/]+\/(catalog|files)\/(.*)$/.exec(pathname) ?? [];
  if (at !== under) return [""];
  try {
    return rest.split("/").map(decodeURIComponent);
  } catch {
    return [];
  }
}

/** The address of an object's page from its name parts (each one URL-encoded, never joined with dots). */
export function addressOf(ws: string, ...parts: string[]): string {
  return `/w/${encodeURIComponent(ws)}/catalog/${parts.map(encodeURIComponent).join("/")}`;
}

/**
 * Every visible securable of a dotted name, relations first: a table and a function may share one.
 * `kind` leaves at most one. None visible is a 404, never an empty list.
 */
export const lookupQuery = (ws: string, name: string, kind?: string) => ({
  queryKey: keys.lookup(ws, name, kind),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/lookup", { params: { path: { ws }, query: { name, kind } } })),
});

export const catalogQuery = (ws: string, cat: string) => ({
  queryKey: keys.catalog(ws, cat),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/catalogs/{cat}", { params: { path: { ws, cat } } })),
});

export const schemaQuery = (ws: string, sch: string) => ({
  queryKey: keys.schema(ws, sch),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/schemas/{sch}", { params: { path: { ws, sch } } })),
});

export const commitsQuery = (ws: string, id: string) => ({
  queryKey: keys.commits(ws, id),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<CommitItem>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/tables/{id}/commits", {
        params: { path: { ws, id }, query: { page_size: "50", page_token: pageParam } },
      }),
    ),
});

export type DroppedKind = DroppedObject["kind"];

/** The kinds Recently deleted filters by, in the order its menu lists them. */
export const DROPPED_KINDS = [
  "catalog",
  "schema",
  "table",
  "view",
  "metric_view",
  "function",
  "volume",
  "registered_model",
] as const satisfies readonly DroppedKind[];

export type DroppedFilters = { kind?: DroppedKind; within?: string; parent?: string };

/**
 * Recently deleted's filters from its address: `kind` (one of {@link DROPPED_KINDS}, anything else is ignored),
 * `within` (a dropped schema or catalog id: what went with its drop) and `parent` (a schema or catalog id, live or
 * dropped: what was directly in it, however it was dropped). `name` is that folder's dotted name, for the page's line
 * only: see {@link withinName}.
 */
export function droppedFilters(params: Pick<URLSearchParams, "get">): DroppedFilters & { name?: string } {
  const kind = params.get("kind");
  const within = params.get("within")?.trim();
  const parent = params.get("parent")?.trim();
  const name = params.get("name")?.trim();
  return {
    ...(DROPPED_KINDS.find((k) => k === kind) ? { kind: kind as DroppedKind } : {}),
    ...(within ? { within } : {}),
    ...(parent ? { parent } : {}),
    ...((within || parent) && name ? { name } : {}),
  };
}

/** The search part of a Recently deleted address for these filters (`""` for none). */
export function droppedSearch(filters: DroppedFilters & { name?: string }): string {
  const q = new URLSearchParams();
  if (filters.kind) q.set("kind", filters.kind);
  if (filters.within) q.set("within", filters.within);
  if (filters.parent) q.set("parent", filters.parent);
  if ((filters.within || filters.parent) && filters.name) q.set("name", filters.name);
  const s = q.toString();
  return s ? `?${s}` : "";
}

/**
 * The folder name the page may say it shows the inside of: the address's `name` only when every row listed is under
 * it, so a hand-made link cannot label one folder's rows with another's name. Undefined otherwise (the page then
 * says "one catalog or schema").
 */
export function withinName(name: string | undefined, items: readonly Pick<DroppedObject, "name">[]) {
  if (!name) return undefined;
  return items.every((i) => i.name.startsWith(`${name}.`)) ? name : undefined;
}

export const droppedQuery = (ws: string, filters: DroppedFilters) => ({
  queryKey: keys.dropped(ws, filters),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<DroppedObject>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/dropped", {
        params: {
          path: { ws },
          query: {
            kind: filters.kind,
            within: filters.within,
            parent: filters.parent,
            page_size: "100",
            page_token: pageParam,
          },
        },
      }),
    ),
});

/**
 * Changes an object's comment on the version the page showed (`If-Match`, quoted); a 412 means someone changed it
 * since.
 */
export async function setComment(ws: string, id: string, version: number, comment: string | null) {
  return body(
    await api.PATCH("/api/v1/w/{ws}/objects/{id}", {
      params: { path: { ws, id }, header: ifMatch(version) },
      body: { comment },
    }),
  );
}

/**
 * UNDROP by id: the route follows the kind. `asName` only after a `409 conflict` (the name was
 * reused): the object comes back under the new last part. The answer counts what came back with it.
 */
export async function undrop(
  ws: string,
  item: Pick<DroppedObject, "id" | "kind">,
  asName?: string,
): Promise<UndropAnswer> {
  const req = { body: { as_name: asName ?? null } };
  switch (item.kind) {
    case "catalog":
      return body(
        await api.POST("/api/v1/w/{ws}/catalogs/{cat}:undrop", { params: { path: { ws, cat: item.id } }, ...req }),
      );
    case "schema":
      return body(
        await api.POST("/api/v1/w/{ws}/schemas/{sch}:undrop", { params: { path: { ws, sch: item.id } }, ...req }),
      );
    default:
      return body(
        await api.POST("/api/v1/w/{ws}/objects/{id}:undrop", { params: { path: { ws, id: item.id } }, ...req }),
      );
  }
}

export type UndropRefusal = "gone" | "name_taken" | "parent_dropped" | "forbidden" | "other";

/**
 * What an undrop's error means on the page: past the period, the name taken (ask for a new one), its schema or
 * catalog still in the trash (`409 not_ready`), not allowed to create this kind there, or another error (a `403
 * quota_exceeded` too: its message says which limit).
 */
export function undropRefusal(error: Pick<ApiError, "status" | "code">): UndropRefusal {
  if (error.status === 404) return "gone";
  if (error.status === 409) return error.code === "not_ready" ? "parent_dropped" : "name_taken";
  if (error.status === 403) return error.code === "quota_exceeded" ? "other" : "forbidden";
  return "other";
}

export type PurgeRefusal = "gone" | "too_large" | "forbidden" | "other";

/**
 * What a purge's error means on the page: no longer in the trash, past the purge safety stop (nothing was purged), a
 * workspace admin's to purge (files, or another owner's rows under it), or another error. The safety stop is told by
 * the error's class: its code is `conflict`, as for any other 409.
 */
export function purgeRefusal(error: Pick<ApiError, "status" | "errorClass">): PurgeRefusal {
  if (error.status === 404) return "gone";
  if (error.status === 409 && error.errorClass === "KRISHIV_PURGE_TOO_LARGE") return "too_large";
  if (error.status === 403) return "forbidden";
  return "other";
}

/** A Recently deleted row with what a cascade dropped with it, newest drop first. */
export type DroppedGroup = { item: DroppedObject; children: DroppedObject[] };

/**
 * Groups a page of dropped rows: a row dropped with a schema or catalog (`within`) goes under it when that parent
 * is in the list, so one UNDROP of the parent is offered for the tree; an orphan (its parent purged or not on this
 * page) stays a row of its own. Order: newest drop first, then name.
 */
export function groupDropped(items: readonly DroppedObject[]): DroppedGroup[] {
  const byId = new Map(items.map((i) => [i.id, { item: i, children: [] as DroppedObject[] }]));
  const roots: DroppedGroup[] = [];
  for (const g of byId.values()) {
    const parent = g.item.within ? byId.get(g.item.within) : undefined;
    if (parent && parent !== g) parent.children.push(g.item);
    else roots.push(g);
  }
  const order = (a: DroppedObject, b: DroppedObject) =>
    b.dropped_at.localeCompare(a.dropped_at) || a.name.localeCompare(b.name);
  roots.sort((a, b) => order(a.item, b.item));
  for (const r of roots) r.children.sort(order);
  return roots;
}

/** Whole days left before the purge (rounded down; 0 on the last day or for a time that cannot be read). */
export function daysLeft(purgeAfter: string, now: number = Date.now()): number {
  const left = Math.floor((Date.parse(purgeAfter) - now) / 86_400_000);
  return Number.isFinite(left) ? Math.max(0, left) : 0;
}

/**
 * A dotted name's parts, as `addressName` writes them and the API answers them: a part in backquotes may hold dots,
 * and a doubled backquote inside it is one backquote. Inverse of `addressName` for one to three parts.
 */
export function nameParts(name: string): string[] {
  const parts: string[] = [];
  let cur = "";
  let quoted = false;
  for (let i = 0; i < name.length; i++) {
    const ch = name[i];
    if (quoted) {
      if (ch === "`" && name[i + 1] === "`") {
        cur += "`";
        i++;
      } else if (ch === "`") quoted = false;
      else cur += ch;
    } else if (ch === "`") quoted = true;
    else if (ch === ".") {
      parts.push(cur);
      cur = "";
    } else cur += ch;
  }
  parts.push(cur);
  return parts;
}

/** PURGE now: not undoable. Once answered it is gone for every reader; its files go after it. */
export async function purge(ws: string, item: Pick<DroppedObject, "id" | "kind">): Promise<PurgeAnswer> {
  return body(
    item.kind === "catalog"
      ? await api.POST("/api/v1/w/{ws}/catalogs/{cat}:purge", { params: { path: { ws, cat: item.id } } })
      : item.kind === "schema"
        ? await api.POST("/api/v1/w/{ws}/schemas/{sch}:purge", { params: { path: { ws, sch: item.id } } })
        : await api.POST("/api/v1/w/{ws}/objects/{id}:purge", { params: { path: { ws, id: item.id } } }),
  );
}

export type ObjectItem = components["schemas"]["ObjectItem"];
export type CatalogColumn = components["schemas"]["CatalogColumn"];

/** One line of an object's Details tab: the field as the catalog API names it, its value as text. */
export type DetailRow = { key: string; value: string };

/** Fields a table page shows first, in this order (`details`); any other field follows by name. */
const DETAIL_ORDER = ["format", "managed", "location", "size_bytes", "snapshots", "time_travel_days"];

/**
 * The Details tab's lines from an object's `details` (each kind's own fields): known fields first, then the rest
 * by name; a byte count through `bytes`, a nested value as JSON, an absent or null value left out.
 */
export function detailRows(details: Record<string, unknown>, bytes: (n: number) => string): DetailRow[] {
  const rank = (k: string) => {
    const at = DETAIL_ORDER.indexOf(k);
    return at < 0 ? DETAIL_ORDER.length : at;
  };
  return Object.entries(details)
    .filter(([, v]) => v !== null && v !== undefined)
    .sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b))
    .map(([key, v]) => ({
      key,
      value:
        typeof v === "number" && key.endsWith("_bytes")
          ? bytes(v)
          : typeof v === "object"
            ? JSON.stringify(v)
            : String(v),
    }));
}

/** Whether a table can be branched: a managed one (Iceberg). One whose details do not say is left to the server. */
export const branchable = (details: Record<string, unknown> | undefined): boolean => details?.managed !== false;

/** Whether a volume keeps its files' versions. One whose details do not say is left to the server. */
export const keepsVersions = (details: Record<string, unknown> | undefined): boolean => details?.versions !== false;

/** Kinds whose page has Columns (`columns` in `GET /objects/{id}` for these only). */
export const HAS_COLUMNS: readonly string[] = ["table", "view", "metric_view"];

/** Kinds that have a Lineage tab, and Rename and Drop buttons. */
export const HAS_LINEAGE: readonly string[] = ["table", "view", "metric_view", "materialized_view", "streaming_table"];

/** Kinds whose grants (and so the owner's name) `GET /grants` answers for; it refuses the others. */
export const HAS_GRANTS: readonly string[] = [
  "catalog",
  "schema",
  "table",
  "view",
  "metric_view",
  "materialized_view",
  "streaming_table",
  "function",
  "volume",
  "secret",
];

/** Kinds with a Sample tab: a metric view is read through its measures, not `SELECT *`. */
export const SAMPLED: readonly string[] = ["table", "view"];
