// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pipeline reads and writes. Keys start with `["w", ws, "pipelines"]`, so a write reloads what it changed.
import type { QueryClient } from "@tanstack/svelte-query";
import type { components } from "#lib/api/schema.gen.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { going } from "./runs.ts";
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { Pipeline, PipelineFile, PipelinePlan, PipelineVersion } from "./model.ts";

type Schemas = components["schemas"];

export const pipelinesKey = (ws: string) => ["w", ws, "pipelines"] as const;
/** Whether this is a list's key: a pipeline may be named `list`. */
export const isList = (key: readonly unknown[]) => key[3] === "list" && typeof key[4] === "object";

/** A read of pipelines. A 403 or 404 to it takes away what was read before: the person may not read it any more, and it
 *  must not come back when a later read fails in another way. A 403, and a list's 404, are about the whole workspace,
 *  another 404 about one pipeline. */
export const readOf =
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
        // Once this read has ended: it would else be cancelled, and who waits for it not hear why. When that part cannot
        // be loaded, all of the workspace's pipelines are read anew.
        setTimeout(() => {
          import("./forget.ts").then(
            (m) => {
              if (error.status === 403 || isList(queryKey)) m.forgetAll(client, ws, had);
              else if (queryKey.length > 4) void m.forgetPart(client, ws, id, queryKey, had);
              else void m.forgetOne(client, ws, id, had);
            },
            () =>
              void client.resetQueries({ queryKey: pipelinesKey(ws), predicate: (q) => q.state.data !== undefined }),
          );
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

export const readPipeline = async (ws: string, pipeline: string): Promise<Pipeline> =>
  body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}", { params: { path: { ws, pipeline } } }));

/** The pipeline at an address, which is its id or its name. */
export const pipelineQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline] as const,
  queryFn: readOf(ws, () => readPipeline(ws, pipeline)),
});

/** Keeps what a change of a pipeline answered at every address it was read by: a page opened by its name reads that one,
 *  and the next read may fail. A name it has no more can be another one's: a page that is open there shows the change
 *  until that address is read again, and for the next page nothing is kept there. */
export function keepPipeline(client: QueryClient, ws: string, now: Pipeline): void {
  client.setQueryData(pipelineQuery(ws, now.id).queryKey, now);
  const read = client.getQueryCache().findAll({
    queryKey: pipelinesKey(ws),
    predicate: ({ queryKey, state }) => queryKey.length === 4 && (state.data as Pipeline | undefined)?.id === now.id,
  });
  for (const query of read) {
    const { queryKey } = query;
    if ([now.id, now.name].includes(String(queryKey[3]))) client.setQueryData(queryKey, now);
    else if (query.isActive()) client.setQueryData(queryKey, now, { updatedAt: 0 });
    else client.removeQueries({ queryKey, exact: true });
  }
}

const ID = /^pl_[0-7][0-9a-hjkmnp-tv-z]{25}$/;

/** The id of the pipeline at the address `at`, which was read as `read`. Its versions and runs are read by it, and what
 *  a person asks for is sent to it: a name can be another pipeline's by then. `undefined` until it is known. */
export const idAt = (at: string, read: Pick<Pipeline, "id"> | undefined): string | undefined =>
  read?.id ?? (ID.test(at) ? at : undefined);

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

/** What the last answer about a version of each pipeline said: whether its files may be read. `at` counts the answers. */
const said = new WeakMap<QueryClient, Map<string, { at: number; files: boolean; begun: number }>>();
let answers = 0;

/** One version; with its files when the person may change the pipeline. One that comes without them says that the person
 *  may not read them any more: the files of its other versions, read before, go too, and those are read again. Answers
 *  can come in another order than the server gave them: one that another contradicted on its way is asked for anew. When
 *  that fails, an answer without files counts, unless one asked for after it came with them. */
export const versionQuery = (ws: string, pipeline: string, number: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "version", number] as const,
  queryFn: async (of: { client: QueryClient; queryKey: readonly unknown[]; signal: AbortSignal }) => {
    const last = said.get(of.client) ?? new Map<string, { at: number; files: boolean; begun: number }>();
    said.set(of.client, last);
    const all = [...pipelinesKey(ws), pipeline, "version"];
    /** An answer that counts. */
    const note = (files: boolean, begun: number) => {
      const before = last.get(all.join("/"));
      // Of answers that agree, the one asked for last says since when it is so.
      const since = before?.files === files ? Math.max(before.begun, begun) : begun;
      last.set(all.join("/"), { at: ++answers, files, begun: since });
      if (files) return;
      const had = {
        queryKey: all,
        predicate: (q: { state: { data?: unknown } }) => !!(q.state.data as PipelineVersion | undefined)?.files,
      };
      for (const { queryKey } of of.client.getQueryCache().findAll(had)) {
        of.client.setQueryData<PipelineVersion>(queryKey, (v) => v && { ...v, files: undefined });
        void of.client.invalidateQueries({ queryKey, exact: true });
      }
    };
    const one = readOf<PipelineVersion>(ws, async () =>
      body(
        await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}", {
          params: { path: { ws, pipeline, number: String(number) } },
        }),
      ),
    );
    /** When an answer without files came that another one contradicted. */
    let withheld: number | undefined;
    for (;;) {
      const begun = answers;
      let read: PipelineVersion;
      try {
        read = await one(of);
      } catch (error) {
        // It counts unless an answer asked for after it came with the files.
        const now = last.get(all.join("/"));
        if (withheld !== undefined && !(now?.files && now.begun >= withheld)) note(false, withheld);
        throw error;
      }
      const files = !!read.files;
      const other = last.get(all.join("/"));
      if (other && other.at > begun && other.files !== files) {
        if (!files) withheld = ++answers;
        continue;
      }
      note(files, begun);
      return read;
    }
  },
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
  // Its answer has no body: 204.
  await api.DELETE("/api/v1/w/{ws}/pipelines/{pipeline}", {
    params: { path: { ws, pipeline: p.id }, header: ifMatch(p.version) },
  });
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

/** The copies people made of a pipeline to test a change, newest first, a page at a time. */
export const copiesQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "copies"] as const,
  queryFn: readOf(ws, async (pageParam) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/copies", {
        params: { path: { ws, pipeline }, query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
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
