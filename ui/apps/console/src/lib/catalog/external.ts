// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// External Postgres databases: connections, their test, and a registered database as a catalog
// whose schemas and tables the database lists live through a compute. Shapes marked "not yet in openapi.json" in
// api/openapi.stub.json are the console's proposal until the server routes them. The console holds no password: a
// connection names a secret.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "./keys.ts";
import { PAGE_PREFIX } from "./address.ts";

type Schemas = components["schemas"];
export type Connection = Schemas["Connection"];
export type Capabilities = Schemas["ConnectionCapabilities"];
export type Operation = Schemas["Operation"];
export type ForeignTable = Schemas["ForeignTable"];

type Page<T> = { items: T[]; next_page_token?: string | null };
const next = <T>(last: Page<T>) => last.next_page_token ?? undefined;
const paged = (page_token: string | undefined) => ({ page_size: "100", page_token });

export const connectionsQuery = (ws: string) => ({
  queryKey: keys.connections(ws),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<Connection>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(await api.GET("/api/v1/w/{ws}/connections", { params: { path: { ws }, query: paged(pageParam) } })),
});

export const connectionQuery = (ws: string, con: string) => ({
  queryKey: keys.connection(ws, con),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/connections/{con}", { params: { path: { ws, con } } })),
});

/** What the last test found; null before the first one (the server's `404`). */
export const capabilitiesQuery = (ws: string, con: string) => ({
  queryKey: keys.connectionCapabilities(ws, con),
  queryFn: async (): Promise<Capabilities | null> => {
    try {
      return body(await api.GET("/api/v1/w/{ws}/connections/{con}/capabilities", { params: { path: { ws, con } } }));
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },
});

export const connectionSessionsQuery = (ws: string, con: string) => ({
  queryKey: keys.connectionSessions(ws, con),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<Schemas["ConnectionSession"]>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/connections/{con}/sessions", {
        params: { path: { ws, con }, query: paged(pageParam) },
      }),
    ),
});

const ENDED: readonly string[] = ["succeeded", "failed", "cancelled"];
/** A test has two minutes on the compute; six waits of 25 seconds cover it and the way there. */
const WAITS = 6;

/**
 * Starts a connection's test (or joins the one running) and waits for its end. Undefined when it has not ended
 * after the time a test has; `signal` stops the waiting, not the test.
 */
export async function testConnection(
  ws: string,
  con: string,
  signal: AbortSignal,
  pauseMs = 1000,
): Promise<Operation | undefined> {
  let op = body(await api.POST("/api/v1/w/{ws}/connections/{con}:test", { params: { path: { ws, con } }, signal }));
  for (let i = 0; i < WAITS && !ENDED.includes(op.state); i++) {
    // A server that answers before the wait is over is not asked again at once.
    if (i > 0) await new Promise((r) => setTimeout(r, pauseMs));
    signal.throwIfAborted();
    op = body(
      await api.GET("/api/v1/w/{ws}/operations/{op}", {
        params: { path: { ws, op: op.id }, query: { wait_seconds: 25 } },
        signal,
      }),
    );
  }
  return ENDED.includes(op.state) ? op : undefined;
}

/** A registered database's schemas. The database gives them no id: the name, unique in a catalog, stands in for it. */
export const foreignSchemasQuery = (ws: string, cat: string) => ({
  queryKey: keys.foreign(ws, cat),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<{ id: string; name: string }>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) => {
    const page = body(
      await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas", {
        params: { path: { ws, cat }, query: paged(pageParam) },
      }),
    );
    return { ...page, items: page.items.map((s) => ({ ...s, id: s.name })) };
  },
});

export const foreignTablesQuery = (ws: string, cat: string, sch: string) => ({
  queryKey: keys.foreign(ws, cat, sch),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: next<ForeignTable & { id: string }>,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) => {
    const page = body(
      await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables", {
        params: { path: { ws, cat, sch }, query: paged(pageParam) },
      }),
    );
    return { ...page, items: page.items.map((t) => ({ ...t, id: t.name })) };
  },
});

export const foreignTableQuery = (ws: string, cat: string, sch: string, tbl: string) => ({
  queryKey: keys.foreign(ws, cat, sch, tbl),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables/{tbl}", {
        params: { path: { ws, cat, sch, tbl } },
      }),
    ),
});

/** No compute took the listing, or the one that did has not answered: the person can start one. */
export const needsCompute = (error: unknown): boolean => error instanceof ApiError && error.code === "not_ready";

export type ConnectionForm = Record<"name" | "host" | "port" | "database" | "user" | "secret", string>;
export type ConnectionField = keyof ConnectionForm;
export const CONNECTION_FIELDS = ["name", "host", "port", "database", "user", "secret"] as const;

/** The fields that cannot be sent as typed. A pasted URL is refused whole: it may hold a password. */
export function connectionProblems(form: ConnectionForm): ConnectionField[] {
  const host = form.host.trim();
  const port = form.port.trim();
  return CONNECTION_FIELDS.filter((f) => {
    if (f === "host") return host === "" || /[\s/@?]/.test(host) || /^[^:]*:\d*$/.test(host);
    if (f === "port") return !/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535;
    return form[f].trim() === "";
  });
}

export function connectionBody(form: ConnectionForm): Schemas["CreateConnection"] {
  return {
    name: form.name.trim(),
    kind: "postgres",
    options: {
      host: form.host.trim(),
      port: Number(form.port.trim()),
      database: form.database.trim(),
      user: form.user.trim(),
    },
    secret_refs: { password: form.secret.trim() },
  };
}

/** The schema names typed with commas between them, each once. */
export const schemaNames = (text: string): string[] => [
  ...new Set(
    text
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s !== ""),
  ),
];

/** A catalog name the console can send: the server has the full rule, `__` is the console's and the catalog's own. */
export const catalogNameOk = (name: string): boolean => name.trim() !== "" && !name.trim().startsWith(PAGE_PREFIX);

/** The name is in use already. */
export const nameTaken = (e: unknown): boolean => e instanceof ApiError && e.status === 409 && e.code === "conflict";
