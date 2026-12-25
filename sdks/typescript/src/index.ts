// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
// The client, written by hand over the generated types (`schema.gen.ts`, from openapi.json): the token,
// errors, repeat keys and paging.
import createClient, { type Client, type Middleware } from "openapi-fetch";
import type { components, paths } from "./schema.gen.ts";

export type { components, operations, paths } from "./schema.gen.ts";

export type Operation = components["schemas"]["Operation"];
export type ErrorEnvelope = components["schemas"]["ErrorEnvelope"];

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
