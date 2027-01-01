// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Files page's places: the volumes a person may read, over every catalog and schema. The API lists objects one
// schema at a time, so one page of this list is a walk with a bound on its requests, and the cursor says where the
// next page goes on. Every list is already filtered to what the caller may see (hidden means absent).
import { api, ApiError, body } from "#lib/api/client.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import { LEVEL_PAGE, type CatalogObject, type CatalogSummary, type SchemaSummary } from "#lib/catalog/queries.ts";

/** The requests one page of places may make, and the schemas it reads side by side. */
export const WALK_REQUESTS = 30;
const SIDE_BY_SIDE = 5;

type Page<T> = { items: T[]; next_page_token?: string | null };
/** What the walk reads, a page at a time; a token is the answer's own. */
export type Reader = {
  catalogs: (token?: string) => Promise<Page<Pick<CatalogSummary, "id" | "kind">>>;
  schemas: (cat: string, token?: string) => Promise<Page<Pick<SchemaSummary, "id">>>;
  volumes: (sch: string, token?: string) => Promise<Page<CatalogObject>>;
};

/** A list still to read, from its start or from a token. */
type Waiting = { id: string; token?: string };
export type Cursor = {
  /** Catalogs whose schemas are still to read, and where their own list goes on (null: it ended). */
  cats: Waiting[];
  more: string | undefined | null;
  schemas: Waiting[];
};
export type Places = { volumes: CatalogObject[]; next?: Cursor };

const START: Cursor = { cats: [], more: undefined, schemas: [] };

/** A catalog or schema dropped, or hidden, since its name was read is skipped; any other failure is the walk's. */
async function orGone<T>(read: Promise<Page<T>>): Promise<Page<T>> {
  try {
    return await read;
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) return { items: [] };
    throw e;
  }
}

/** One page: up to `budget` requests from `from` on. `next` is absent when everything was read. */
export async function walk(read: Reader, from: Cursor = START, budget = WALK_REQUESTS): Promise<Places> {
  const cats = [...from.cats];
  const schemas = [...from.schemas];
  let more = from.more;
  const volumes: CatalogObject[] = [];
  for (let left = budget; left > 0;) {
    const some = schemas.splice(0, Math.min(SIDE_BY_SIDE, left));
    if (some.length > 0) {
      left -= some.length;
      const pages = await Promise.all(some.map((s) => orGone(read.volumes(s.id, s.token))));
      pages.forEach((page, i) => {
        volumes.push(...page.items);
        const id = some[i]?.id;
        if (page.next_page_token && id !== undefined) schemas.unshift({ id, token: page.next_page_token });
      });
      continue;
    }
    const cat = cats.shift();
    if (cat) {
      left -= 1;
      const page = await orGone(read.schemas(cat.id, cat.token));
      schemas.push(...page.items.map(({ id }) => ({ id })));
      if (page.next_page_token) cats.unshift({ id: cat.id, token: page.next_page_token });
      continue;
    }
    if (more === null) return { volumes };
    left -= 1;
    const page = await read.catalogs(more);
    // An external database's catalog holds its tables only, and asking for its schemas asks the database.
    cats.push(...page.items.filter((c) => c.kind !== "foreign").map(({ id }) => ({ id })));
    more = page.next_page_token ?? null;
  }
  const done = more === null && cats.length === 0 && schemas.length === 0;
  return done ? { volumes } : { volumes, next: { cats, more, schemas } };
}

/** The caller's own volume by the name every person may use for it: the server reads `me` as their personal schema. */
export const MY_FILES = "me.files";

export type Place = Pick<CatalogObject, "id" | "full_name"> & { mine: boolean };

/**
 * The person's own volume, then the volumes of the pages read so far by full name, each once. `mine` comes from the
 * lookup of `MY_FILES` and never from a name: an admin's list holds other people's personal volumes too.
 */
export function placesOf(pages: readonly Places[], mine?: Pick<Place, "id" | "full_name">): Place[] {
  const byId = new Map(pages.flatMap((p) => p.volumes).map((v) => [v.id, v]));
  if (mine) byId.delete(mine.id);
  const rest = [...byId.values()].sort((a, b) => a.full_name.localeCompare(b.full_name));
  return [
    ...(mine ? [{ id: mine.id, full_name: mine.full_name, mine: true }] : []),
    ...rest.map(({ id, full_name }) => ({ id, full_name, mine: false })),
  ];
}

const reader = (ws: string, kind: "volume" | "table" = "volume"): Reader => {
  const page = (token?: string) => ({ page_size: String(LEVEL_PAGE), page_token: token });
  return {
    catalogs: async (token) =>
      body(await api.GET("/api/v1/w/{ws}/catalogs", { params: { path: { ws }, query: page(token) } })),
    schemas: async (cat, token) =>
      body(
        await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas", { params: { path: { ws, cat }, query: page(token) } }),
      ),
    volumes: async (sch, token) =>
      body(
        await api.GET("/api/v1/w/{ws}/schemas/{sch}/objects", {
          params: { path: { ws, sch }, query: { ...page(token), kind } },
        }),
      ),
  };
};

export const placesQuery = (ws: string) => ({
  queryKey: keys.places(ws),
  initialPageParam: undefined as Cursor | undefined,
  getNextPageParam: (last: Places) => last.next,
  queryFn: ({ pageParam }: { pageParam: Cursor | undefined }) => walk(reader(ws), pageParam),
  // A refetch walks every page again, so going from volume to volume does not start one.
  staleTime: 60_000,
});

/** The tables a person may read, found as the volumes are: a file's rows can go into one of them. */
export const tablesQuery = (ws: string) => ({
  queryKey: keys.tables(ws),
  initialPageParam: undefined as Cursor | undefined,
  getNextPageParam: (last: { next?: Cursor }) => last.next,
  queryFn: async ({ pageParam }: { pageParam: Cursor | undefined }) => {
    const { volumes, next } = await walk(reader(ws, "table"), pageParam);
    return { tables: volumes.map((t) => t.full_name), ...(next ? { next } : {}) };
  },
  staleTime: 60_000,
});

/** A schema a volume can be made in, by the name a person knows it by. */
export type Room = { id: string; name: string; catalog: string; schema: string; personal: boolean };
type RoomCursor = { catalogs: { id: string; name: string; token?: string }[]; more: string | undefined | null };

/** The schemas of the platform's own catalogs, some reads at a time. */
export const roomsQuery = (ws: string) => ({
  queryKey: keys.rooms(ws),
  initialPageParam: { catalogs: [], more: undefined } as RoomCursor,
  getNextPageParam: (last: { next: RoomCursor }) =>
    last.next.more === null && last.next.catalogs.length === 0 ? undefined : last.next,
  queryFn: async ({ pageParam }: { pageParam: RoomCursor }) => {
    const catalogs = [...pageParam.catalogs];
    let more = pageParam.more;
    const rooms: Room[] = [];
    const page = (token?: string) => ({ page_size: String(LEVEL_PAGE), page_token: token });
    for (let left = WALK_REQUESTS; left > 0; left--) {
      const cat = catalogs.shift();
      if (cat) {
        const read = await orGone(reader(ws).schemas(cat.id, cat.token) as Promise<Page<SchemaSummary>>);
        rooms.push(
          ...read.items.map((s) => ({
            id: s.id,
            name: `${cat.name}.${s.name}`,
            catalog: cat.name,
            schema: s.name,
            personal: !!s.personal_of,
          })),
        );
        if (read.next_page_token) catalogs.unshift({ ...cat, token: read.next_page_token });
      } else if (more === null) break;
      else {
        const read = body(await api.GET("/api/v1/w/{ws}/catalogs", { params: { path: { ws }, query: page(more) } }));
        catalogs.push(...read.items.filter((c) => c.kind === "managed").map(({ id, name }) => ({ id, name })));
        more = read.next_page_token ?? null;
      }
    }
    return { rooms, next: { catalogs, more } };
  },
});
