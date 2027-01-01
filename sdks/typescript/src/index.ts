// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
// The client, written by hand over the generated types (`schema.gen.ts`, from openapi.json): the token,
// errors, repeat keys, paging and waiting on long work.
import createClient, { type Client, type Middleware } from "openapi-fetch";
import type { components, paths } from "./schema.gen.ts";

export type { components, operations, paths } from "./schema.gen.ts";

export type Operation = components["schemas"]["Operation"];
export type ErrorEnvelope = components["schemas"]["ErrorEnvelope"];
export type PipelineRun = components["schemas"]["PipelineRun"];

/** An answer with an error status, in the API's one error shape. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string | undefined;
  readonly errorClass: string | undefined;
  /** Quote it when asking for help. */
  readonly supportId: string | undefined;
  /** The seconds to wait, when the answer carried `Retry-After`. */
  readonly retryAfterSeconds: number | undefined;
  readonly body: ErrorEnvelope | undefined;

  constructor(status: number, body: ErrorEnvelope | undefined, retryAfterSeconds?: number) {
    super(body?.error.message ?? `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = body?.error.code;
    this.errorClass = body?.error.class ?? undefined;
    this.supportId = body?.error.support_id;
    this.retryAfterSeconds = retryAfterSeconds;
    this.body = body;
  }
}

export interface Options {
  /** The installation's address, `https://platform.example.com`. */
  baseUrl: string;
  /** An API token. */
  token: string;
  fetch?: (request: Request) => Promise<Response>;
}

/** `url` without the slashes at its end. A loop: `/\/+$/` takes quadratic time on many slashes in the middle. */
function withoutTrailingSlashes(url: string): string {
  let end = url.length;
  while (end > 0 && url[end - 1] === "/") end--;
  return url.slice(0, end);
}

/**
 * A typed client of one installation: `client.GET("/api/v1/w/{ws}/computes", ...)`. Every `POST` carries an
 * `Idempotency-Key` (set your own to make a retry of yours safe too); an error status throws `ApiError`.
 * A deprecated operation is named once on `console.warn`.
 */
export function createKrishivClient(options: Options): Client<paths> {
  const client = createClient<paths>({
    baseUrl: withoutTrailingSlashes(options.baseUrl),
    fetch: options.fetch,
    // Following a redirect could send the token elsewhere.
    redirect: "error",
  });
  const warned = new Set<string>();
  const middleware: Middleware = {
    onRequest({ request }) {
      request.headers.set("Authorization", `Bearer ${options.token}`);
      if (request.method === "POST" && !request.headers.has("Idempotency-Key")) {
        request.headers.set("Idempotency-Key", crypto.randomUUID());
      }
      return request;
    },
    async onResponse({ request, response, schemaPath }) {
      const operation = `${request.method} ${schemaPath}`;
      if (response.headers.has("Deprecation") && !warned.has(operation)) {
        warned.add(operation);
        const sunset = response.headers.get("Sunset");
        console.warn(`krishiv: ${operation} is deprecated${sunset ? ` and stops working after ${sunset}` : ""}`);
      }
      if (response.ok) return undefined;
      const body = (await response.clone().json().catch(() => undefined)) as ErrorEnvelope | undefined;
      const after = response.headers.get("Retry-After");
      throw new ApiError(
        response.status,
        body?.error ? body : undefined,
        after !== null && /^\d+$/.test(after) ? Number(after) : undefined,
      );
    },
  };
  client.use(middleware);
  return client;
}

/** Every item of a list, page after page: `paginate((page_token) => ...one page...)`. */
export async function* paginate<T>(
  page: (pageToken: string | undefined) => Promise<{ items: T[]; next_page_token?: string | null }>,
): AsyncGenerator<T, void, undefined> {
  let token: string | undefined;
  do {
    const answer = await page(token);
    yield* answer.items;
    token = answer.next_page_token ?? undefined;
  } while (token);
}

/** Long work that ended as `failed` or `cancelled`. */
export class OperationFailed extends Error {
  readonly operation: Operation;

  constructor(operation: Operation) {
    super(`operation ${operation.id} ${operation.state}: ${JSON.stringify(operation.error ?? null)}`);
    this.name = "OperationFailed";
    this.operation = operation;
  }
}

/** A pipeline update that ended as `failed` or `cancelled`. */
export class PipelineUpdateFailed extends Error {
  readonly update: PipelineRun;

  constructor(update: PipelineRun) {
    super(`pipeline update ${update.id} ${update.state}: ${update.error_message ?? null}`);
    this.name = "PipelineUpdateFailed";
    this.update = update;
  }
}

/** The wait ran out. The work itself goes on. */
export class WaitTimeout extends Error {
  constructor(what: string) {
    super(`${what} has not ended`);
    this.name = "WaitTimeout";
  }
}

// The longest one `GET` of an operation may wait on the server.
const WAIT_SECONDS = 30;
const OPERATION_FINISHED = new Set(["succeeded", "failed", "cancelled"]);
const UPDATE_FINISHED = new Set(["completed", "failed", "cancelled"]);

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * Waits for long work to end, such as a table load. `workspace` is the one the operation was started in;
 * leave it out for an operation of the organization, such as making a workspace. Throws `OperationFailed`,
 * or `WaitTimeout` after `timeoutMs` (10 minutes).
 */
export async function wait(
  client: Client<paths>,
  operation: Operation,
  options: { workspace?: string; timeoutMs?: number } = {},
): Promise<Operation> {
  const { workspace, timeoutMs = 600_000 } = options;
  const deadline = Date.now() + timeoutMs;
  let current = operation;
  while (!OPERATION_FINISHED.has(current.state)) {
    const left = deadline - Date.now();
    if (left <= 0) throw new WaitTimeout(`operation ${current.id}`);
    const query = { wait_seconds: Math.min(WAIT_SECONDS, Math.floor(left / 1000)) };
    const asked = Date.now();
    const answer =
      workspace === undefined
        ? await client.GET("/api/v1/org/operations/{op}", { params: { path: { op: current.id }, query } })
        : await client.GET("/api/v1/w/{ws}/operations/{op}", {
            params: { path: { ws: workspace, op: current.id }, query },
          });
    // An error status has thrown in the client, so there is a body.
    current = answer.data!;
    // A server that answers at once must not be asked in a tight loop.
    if (!OPERATION_FINISHED.has(current.state) && Date.now() - asked < 1000) {
      await sleep(Math.max(0, Math.min(1000, deadline - Date.now())));
    }
  }
  if (current.state !== "succeeded") throw new OperationFailed(current);
  return current;
}

/**
 * Waits for a pipeline update to end, such as the answer of `:run`. `workspace` and `pipeline` are the ids
 * the update was started with. Throws `PipelineUpdateFailed`, or `WaitTimeout` after `timeoutMs` (1 hour).
 */
export async function waitForPipelineUpdate(
  client: Client<paths>,
  update: PipelineRun,
  options: { workspace: string; pipeline: string; timeoutMs?: number; pollMs?: number },
): Promise<PipelineRun> {
  const { workspace, pipeline, timeoutMs = 3_600_000, pollMs = 2000 } = options;
  const deadline = Date.now() + timeoutMs;
  let current = update;
  while (!UPDATE_FINISHED.has(current.state)) {
    const left = deadline - Date.now();
    if (left <= 0) throw new WaitTimeout(`pipeline update ${current.id}`);
    await sleep(Math.min(pollMs, left));
    const answer = await client.GET("/api/v1/w/{ws}/pipelines/{pipeline}/updates/{update}", {
      params: { path: { ws: workspace, pipeline, update: current.id } },
    });
    current = answer.data!;
  }
  if (current.state !== "completed") throw new PipelineUpdateFailed(current);
  return current;
}
