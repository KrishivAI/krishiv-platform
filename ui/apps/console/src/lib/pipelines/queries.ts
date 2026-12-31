// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pipeline reads and writes. Keys start with `["w", ws, "pipelines"]`, so a write reloads what it changed.
import type { components } from "#lib/api/schema.gen.ts";
import { LIVE_POLL_MS } from "#lib/queries/live.ts";
import { going } from "./runs.ts";
import { api, body, ifMatch } from "#lib/api/client.ts";
import type { Pipeline, PipelineFile, PipelinePlan, PipelineVersion } from "./model.ts";

type Schemas = components["schemas"];

export const pipelinesKey = (ws: string) => ["w", ws, "pipelines"] as const;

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
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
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
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

export const pipelineQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline] as const,
  queryFn: async (): Promise<Pipeline> =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}", { params: { path: { ws, pipeline } } })),
});

/** The versions of a pipeline without their files, newest first. */
export const versionsQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "versions"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions", {
        params: { path: { ws, pipeline }, query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** One version; with its files when the person may change the pipeline. */
export const versionQuery = (ws: string, pipeline: string, number: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "version", number] as const,
  queryFn: async (): Promise<PipelineVersion> =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions/{number}", {
        params: { path: { ws, pipeline, number: String(number) } },
      }),
    ),
});

/** How a version stands, from the list: that one comes without the files. `null` when it is no longer near the top. */
export const deployStateQuery = (ws: string, pipeline: string, number: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "state", number] as const,
  queryFn: async (): Promise<PipelineVersion | null> => {
    const newest = body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/versions", {
        params: { path: { ws, pipeline }, query: { page_size: 50 } },
      }),
    );
    return newest.items.find((v) => v.number === number) ?? null;
  },
});

/** The number of the version that the engine has as `engine`, which is what a plan was compared with. Not always the
 * live one: a deploy that stopped half-way is in the engine before it is live here. `null` when none of the versions is
 * known to be that one. A number that was found stays. */
export const deployedAsQuery = (ws: string, pipeline: string, engine: number) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "deployed-as", engine] as const,
  staleTime: (q: { state: { data?: number | null } }) => (q.state.data == null ? 0 : ("static" as const)),
  queryFn: async (): Promise<number | null> => {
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
  },
});

/** What the last check found, for someone who may only read the pipeline. */
export const changesQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "plan"] as const,
  queryFn: async (): Promise<Schemas["PipelineChanges"]> =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/plan", { params: { path: { ws, pipeline } } })),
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
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/updates", {
        params: {
          path: { ws, pipeline },
          query: { page_size: 50, ...(pageParam ? { page_token: pageParam } : {}) },
        },
      }),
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
  queryFn: async (): Promise<Schemas["PipelineRun"]> =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}", {
        params: { path: { ws, pipeline, update } },
      }),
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
  queryFn: async (): Promise<Schemas["PipelineGraph"]> =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/graph", { params: { path: { ws, pipeline } } })),
});

/** What happened in the runs of the last 30 days, newest first, a page at a time. */
export const eventsQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "events"] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/events", {
        params: { path: { ws, pipeline }, query: { page_size: 200, ...(pageParam ? { page_token: pageParam } : {}) } },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** What starts the pipeline besides a person. */
export const triggersQuery = (ws: string, pipeline: string) => ({
  queryKey: [...pipelinesKey(ws), pipeline, "triggers"] as const,
  queryFn: async (): Promise<Schemas["PipelineTriggers"]> =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/triggers", { params: { path: { ws, pipeline } } })),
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
