// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pipeline reads and writes. Keys start with `["w", ws, "pipelines"]`, so a write reloads what it changed.
import type { Query, QueryClient } from "@tanstack/svelte-query";
import type { components } from "#lib/api/schema.gen.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { resetEach } from "#lib/queries/reset.ts";
import { going } from "./runs.ts";
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { Pipeline, PipelineFile, PipelinePlan, PipelineVersion } from "./model.ts";

type Schemas = components["schemas"];

export const pipelinesKey = (ws: string) => ["w", ws, "pipelines"] as const;

/** When what was read was last forgotten, by its key. */
const forgot = new WeakMap<QueryClient, Map<string, number>>();
const AGAIN_MS = 30_000;

/** Whether to hide what was read under `key`, or to ask for it again where it stands. `had`: the refused read had an
 *  answer before. One that had none can be asked each time what may still be read is shown, so that is then hidden only
 *  once in a while, else it would be asked for without end. */
function hides(client: QueryClient, key: readonly string[], had: boolean): boolean {
  const last = forgot.get(client) ?? new Map<string, number>();
  const at = key.join("/");
  const hide = had || !(Math.abs(Date.now() - (last.get(at) ?? -Infinity)) < AGAIN_MS);
  if (hide) forgot.set(client, last.set(at, Date.now()));
  return hide;
}

const wasRead = (q: Query) => q.state.data !== undefined;
const onItsWay = (q: Query) => q.state.fetchStatus !== "idle";

function askAgain(client: QueryClient, queryKey: readonly string[]): void {
  client.removeQueries({ queryKey, predicate: wasRead, type: "inactive" });
  void client.invalidateQueries({ queryKey, predicate: wasRead });
}

/** Forgets what was read of the workspace's pipelines, also by a read on its way, which may be from before. What a page
 *  still shows is asked for again. */
function forgetAll(client: QueryClient, ws: string, had: boolean): void {
  const queryKey = pipelinesKey(ws);
  const hide = hides(client, queryKey, had);
  resetEach(client, { queryKey, predicate: (q) => (wasRead(q) ? hide : onItsWay(q)) });
  if (!hide) askAgain(client, queryKey);
}

type Listed = { pages: { items: Pipeline[] }[] };

/** Forgets one pipeline that is gone, and takes it out of the lists. What was read of the others stays: a form on one of
 *  them may hold unsaved text. */
async function forgetOne(client: QueryClient, ws: string, id: string, had: boolean): Promise<void> {
  const queryKey = [...pipelinesKey(ws), id];
  const hide = hides(client, queryKey, had);
  if (hide) resetEach(client, { queryKey, predicate: (q) => wasRead(q) || onItsWay(q) });
  else askAgain(client, queryKey);

  const inLists = [...pipelinesKey(ws), "list"];
  // One on its way for the first time may be from before, and has nothing yet to take it out of.
  if (hide) resetEach(client, { queryKey: inLists, predicate: (q) => !wasRead(q) && onItsWay(q) });
  const due = new Set(
    client.getQueryCache().findAll({
      queryKey: inLists,
      predicate: (q) => {
        const pages = (q.state.data as Listed | undefined)?.pages;
        return !!pages && ((hide && onItsWay(q)) || pages.some((p) => p.items.some((x) => x.id === id)));
      },
    }),
  );
  const lists = { predicate: (q: Query) => due.has(q) };
  await client.cancelQueries(lists);
  client.setQueriesData<Listed>(
    lists,
    (now) => now && { ...now, pages: now.pages.map((p) => ({ ...p, items: p.items.filter((x) => x.id !== id) })) },
  );
  void client.invalidateQueries(lists);
}

/** After a `404` to a read of something of pipeline `id`: a run or a version that is not there, a part that a deleted
 *  pipeline has no more, or the pipeline is gone. Only the pipeline's own read tells. */
async function forgetPart(
  client: QueryClient,
  ws: string,
  id: string,
  queryKey: readonly unknown[],
  had: boolean,
): Promise<void> {
  if (had) resetEach(client, { queryKey, exact: true });
  const there = await readPipeline(ws, id).then(
    () => true,
    () => false,
  );
  if (!there) await forgetOne(client, ws, id, had);
}

/** A read of pipelines. A 403 or 404 to it takes away what was read before: the person may not read it any more, and it
 *  must not come back when a later read fails in another way. A 403, and a list's 404, are about the whole workspace,
 *  another 404 about one pipeline. */
const readOf =
  <T>(ws: string, read: (pageParam: string | undefined) => Promise<T>) =>
  async (of: {
    client: QueryClient;
    queryKey: readonly unknown[];
    signal: AbortSignal;
    pageParam?: unknown;
  }): Promise<T> => {
    try {
      return await read(of.pageParam as string | undefined);
    } catch (error) {
      // `signal` is looked at only here: a read that has looked at it stops when its page is left.
      if (error instanceof ApiError && [403, 404].includes(error.status) && !of.signal.aborted) {
        const { client, queryKey } = of;
        const had = client.getQueryData(queryKey) !== undefined;
        const id = String(queryKey[3]);
        // Once this read has ended: it would else be cancelled, and who waits for it not hear why.
        setTimeout(() => {
          if (error.status === 403 || id === "list") forgetAll(client, ws, had);
          else if (queryKey.length > 4) void forgetPart(client, ws, id, queryKey, had);
          else void forgetOne(client, ws, id, had);
        });
      }
      throw error;
    }
  };

export interface PipelineFilter {
  /** Only the person's own. */
  mine: boolean;
  /** The deleted ones in place of the others. */
  deleted: boolean;
  /** Part of the name. */
  q: string;
}

/** The pipelines the person may read, newest first, a page at a time. */
export const pipelinesQuery = (ws: string, filter: PipelineFilter) => ({
  queryKey: [...pipelinesKey(ws), "list", filter] as const,
  queryFn: readOf(ws, async (pageParam) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines", {
        params: {
          path: { ws },
          query: {
            page_size: 50,
            ...(filter.mine ? { owner: "me" } : {}),
            ...(filter.deleted ? { deleted: "true" } : {}),
            ...(filter.q ? { q: filter.q } : {}),
            ...(pageParam ? { page_token: pageParam } : {}),
          },
        },
      }),
    ),
  ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

const readPipeline = async (ws: string, pipeline: string): Promise<Pipeline> =>
  body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}", { params: { path: { ws, pipeline } } }));

export const pipelineQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline] as const,
  queryFn: readOf<Pipeline>(ws, () => readPipeline(ws, pipeline)),
});

/** The versions of a pipeline without their files, newest first. */
export const versionsQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "versions"] as const,
  queryFn: readOf(ws, async (pageParam) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions", {
        params: { path: { ws, pipeline }, query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** One version; with its files when the person may change the pipeline. */
export const versionQuery = (ws: string, pipeline: string, number: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "version", number] as const,
  queryFn: readOf<PipelineVersion>(ws, async () =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}", {
        params: { path: { ws, pipeline, number: String(number) } },
      }),
    ),
  ),
});

/** How a version stands, from the list: that one comes without the files. `null` when it is no longer near the top. */
export const deployStateQuery = (ws: string, pipeline: string, number: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "state", number] as const,
  queryFn: readOf<PipelineVersion | null>(ws, async () => {
    const newest = body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions", {
        params: { path: { ws, pipeline }, query: { page_size: 50 } },
      }),
    );
    return newest.items.find((v) => v.number === number) ?? null;
  }),
});

/** The number of the version that the engine has as `engine`, which is what a plan was compared with. Not always the
 * live one: a deploy that stopped half-way is in the engine before it is live here. `null` when none of the versions is
 * known to be that one. A number that was found stays. */
export const deployedAsQuery = (ws: string, pipeline: string, engine: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "deployed-as", engine] as const,
  staleTime: (q: { state: { data?: number | null } }) => (q.state.data == null ? 0 : ("static" as const)),
  queryFn: readOf<number | null>(ws, async () => {
    let token: string | null | undefined;
    do {
      const read: { items: PipelineVersion[]; next_page_token?: string | null } = body(
        await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions", {
          params: { path: { ws, pipeline }, query: { page_size: 50, ...(token ? { page_token: token } : {}) } },
        }),
      );
      const found = read.items.find((v) => v.engine_version === engine);
      if (found) return found.number;
      token = read.next_page_token;
    } while (token);
    return null;
  }),
});

/** What the last check found, for someone who may only read the pipeline. */
export const changesQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "plan"] as const,
  queryFn: readOf<Schemas["PipelineChanges"]>(ws, async () =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/plan", { params: { path: { ws, pipeline } } })),
  ),
});

/** A new pipeline with the server's example files. */
export const createPipeline = async (ws: string, name: string, description: string): Promise<Pipeline> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines", {
      params: { path: { ws } },
      body: { name, ...(description ? { description } : {}) },
    }),
  );

export const patchPipeline = async (
  ws: string,
  p: Pick<Pipeline, "id" | "version">,
  change: { name?: string; description?: string; files?: PipelineFile[] },
): Promise<Pipeline> =>
  body(
    await api.PATCH("/api/v1/w/{ws}/pipelines/{pipeline}", {
      params: { path: { ws, pipeline: p.id }, header: ifMatch(p.version) },
      body: change,
    }),
  );

export const deletePipeline = async (ws: string, p: Pick<Pipeline, "id" | "version">): Promise<void> => {
  body(
    await api.DELETE("/api/v1/w/{ws}/pipelines/{pipeline}", {
      params: { path: { ws, pipeline: p.id }, header: ifMatch(p.version) },
    }),
  );
};

export const restorePipeline = async (ws: string, pipeline: string): Promise<Pipeline> =>
  body(await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:undelete", { params: { path: { ws, pipeline } } }));

/** Checks the newest saved version. `signal` stops the wait, not the check. */
export const checkPipeline = async (ws: string, pipeline: string, signal?: AbortSignal): Promise<PipelinePlan> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:validate", {
      params: { path: { ws, pipeline } },
      ...(signal ? { signal } : {}),
    }),
  );

export const deployPipeline = async (
  ws: string,
  pipeline: string,
  request: Schemas["DeployPipeline"],
  headers: Record<string, string>,
): Promise<PipelineVersion> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:deploy", {
      params: { path: { ws, pipeline } },
      body: request,
      headers,
    }),
  );

/** Goes on with a deploy that stopped half-way. */
export const resumeDeploy = async (
  ws: string,
  pipeline: string,
  headers: Record<string, string>,
): Promise<PipelineVersion> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:resume-deploy", {
      params: { path: { ws, pipeline } },
      headers,
    }),
  );

export const runsQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "runs"] as const,
  queryFn: readOf(ws, async (pageParam) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/updates", {
        params: {
          path: { ws, pipeline },
          query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
    ),
  ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** The runs, read again while one that is shown is under way. Each reader of them polls alike. */
export const liveRunsQuery = (ws: string, pipeline: string) => ({
  ...runsQuery(ws, pipeline),
  refetchInterval: (q: { state: { data?: { pages: { items: Schemas["PipelineRun"][] }[] } } }) =>
    q.state.data?.pages.some((p) => p.items.some(going)) ? LIVE_POLL_MS : (false as const),
});

export const runQuery = (ws: string, pipeline: string, update: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "run", update] as const,
  queryFn: readOf<Schemas["PipelineRun"]>(ws, async () =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}", {
        params: { path: { ws, pipeline, update } },
      }),
    ),
  ),
});

/** Asks for a run. One asked for while another waits joins the waiting one, and the answer is that one. */
export const runPipeline = async (
  ws: string,
  pipeline: string,
  request: Schemas["RunPipeline"],
  headers: Record<string, string>,
): Promise<Schemas["PipelineRun"]> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:run", {
      params: { path: { ws, pipeline } },
      body: request,
      headers,
    }),
  );

/** Cancels the run that waits and asks the one at work to stop after the dataset it is at. */
export const stopPipeline = async (
  ws: string,
  pipeline: string,
  headers: Record<string, string>,
): Promise<Schemas["StoppedRuns"]> =>
  body(await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:stop", { params: { path: { ws, pipeline } }, headers }));

/** The datasets of the version that is deployed. A pipeline that was never deployed has none, and the answer is 409. */
export const graphQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "graph"] as const,
  queryFn: readOf<Schemas["PipelineGraph"]>(ws, async () =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/graph", { params: { path: { ws, pipeline } } })),
  ),
});

/** What happened in the runs of the last 30 days, newest first, a page at a time. */
export const eventsQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "events"] as const,
  queryFn: readOf(ws, async (pageParam) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/events", {
        params: { path: { ws, pipeline }, query: { page_size: 200, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** What starts the pipeline besides a person. */
export const triggersQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "triggers"] as const,
  queryFn: readOf<Schemas["PipelineTriggers"]>(ws, async () =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/triggers", { params: { path: { ws, pipeline } } })),
  ),
});

/** Replaces every trigger of the pipeline. */
export const setTriggers = async (
  ws: string,
  pipeline: string,
  triggers: Schemas["PipelineTrigger"][],
): Promise<Schemas["PipelineTriggers"]> =>
  body(
    await api.PUT("/api/v1/w/{ws}/pipelines/{pipeline}/triggers", {
      params: { path: { ws, pipeline } },
      body: { triggers },
    }),
  );

/** Starts no run until it is resumed. The run that waits is cancelled, the one at work goes on to its end. */
export const pausePipeline = async (ws: string, pipeline: string, headers: Record<string, string>): Promise<Pipeline> =>
  body(await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:pause", { params: { path: { ws, pipeline } }, headers }));

/** Lets triggers and people start runs again. It starts none itself. */
export const resumePipeline = async (
  ws: string,
  pipeline: string,
  headers: Record<string, string>,
): Promise<Pipeline> =>
  body(await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:resume", { params: { path: { ws, pipeline } }, headers }));
