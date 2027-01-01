// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The calls of Load data: the file's version, the load (a preview, or a write) and its operation, and the
// preview's rows. A load names one version of the file, so the rows checked are the rows loaded: a file changed in
// between is refused (`KRISHIV_FILE_CHANGED`), never loaded unseen.
import { ApiError, api, body } from "#lib/api/client.ts";
import { publicId } from "#lib/api/public-id.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "./keys.ts";

type Schemas = components["schemas"];
export type LoadRequest = Schemas["TableLoadRequest"];
export type Operation = Schemas["Operation"];
type ResultPage = Schemas["ResultPage"];

export const FILE_CHANGED = "KRISHIV_FILE_CHANGED";
const OUTCOME_UNKNOWN = "KRISHIV_LOAD_OUTCOME_UNKNOWN";

const ENDED: readonly string[] = ["succeeded", "failed", "cancelled"];
/** The operation is over: in a state that ends one, or, in a state this console does not know, with its end time set. */
export const ended = (op: Operation | undefined): boolean =>
  op !== undefined && (ENDED.includes(op.state) || Boolean(op.finished_at));
/** The load is over and nobody knows whether it wrote: the server says so, or its end is a state not known here. */
export const outcomeUnknown = (op: Operation | undefined): boolean =>
  op !== undefined &&
  ended(op) &&
  (!ENDED.includes(op.state) || (op.state === "failed" && op.error?.class === OUTCOME_UNKNOWN));

const GONE: readonly string[] = ["KRISHIV_STATEMENT_EXPIRED", "KRISHIV_STATEMENT_PAGE_GONE"];
/** The preview's rows are no longer kept: asking for them again cannot help, reading the file again can. */
export const previewGone = (error: unknown): boolean => error instanceof ApiError && GONE.includes(error.errorClass);

/** The version a load names: the live file's current one. Undefined when the volume holds none. */
export async function currentVersion(ws: string, vol: string, path: string): Promise<string | undefined> {
  const { versions } = body(
    await api.GET("/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions", {
      params: { path: { ws, vol, path }, query: { page_size: 1 } },
    }),
  );
  return versions[0]?.version;
}

/**
 * Starts a load. `key` is its Idempotency-Key: the same request with the same key is one load. The
 * server frees the key of a load it refused, so a retry of the request may always send the same one.
 */
export const startLoad = async (ws: string, load: LoadRequest, key: string): Promise<Operation> =>
  body(
    await api.POST("/api/v1/w/{ws}/table-loads", {
      params: { path: { ws }, header: { "Idempotency-Key": key } },
      // The catalog answers a volume's stored UUID; a load takes its public id.
      body: { ...load, source: { ...load.source, volume: publicId("vol", load.source.volume) } },
    }),
  );

/** Each read waits this long at the server; the progress the page shows is at most this old. */
const WAIT_SECONDS = 5;
const PAUSE_MS = 1_000;

/** A load's operation, read until it ends: up to an hour for a write. */
export const loadQuery = (ws: string, op: string | undefined) => ({
  queryKey: keys.tableLoad(ws, op ?? ""),
  queryFn: async ({ signal }: { signal: AbortSignal }) =>
    body(
      await api.GET("/api/v1/w/{ws}/operations/{op}", {
        params: { path: { ws, op: op ?? "" }, query: { wait_seconds: WAIT_SECONDS } },
        signal,
      }),
    ),
  enabled: op !== undefined,
  staleTime: 0,
  refetchOnWindowFocus: false,
  refetchInterval: (q: { state: { data?: Operation } }) => (ended(q.state.data) ? false : PAUSE_MS),
  retry: false,
});

/** A preview's rows, page by page: read once, since the server keeps them for a short time only. */
export const previewQuery = (ws: string, op: string, enabled: boolean) => ({
  queryKey: keys.tableLoadPreview(ws, op),
  queryFn: async ({ pageParam }: { pageParam: string | undefined }): Promise<ResultPage> =>
    body(
      await api.GET("/api/v1/w/{ws}/table-loads/{operation}/preview", {
        params: { path: { ws, operation: op }, query: pageParam ? { page_token: pageParam } : {} },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: ResultPage) => last.next_page_token ?? undefined,
  enabled,
  staleTime: Infinity,
  gcTime: 5 * 60_000,
  refetchOnWindowFocus: false,
  refetchOnReconnect: false,
  retry: false,
});
