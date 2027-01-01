// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The module that calls the API with `fetch` (ESLint refuses `fetch` and `EventSource` outside it, `data-plane.ts`,
// `part.ts` and `stream.ts`). It adds the CSRF
// header a cookie session needs, the person a write is made for, an `Idempotency-Key` on the operations in
// `idempotent.gen.ts`, and turns the error object into one typed error.
import createClient, { type Middleware } from "openapi-fetch";
import { IDEMPOTENT_OPERATIONS } from "./idempotent.gen";
import type { components, paths } from "./schema.gen";
import { personKnown, readPersonAgain } from "../person";
import { publicId } from "./public-id";
import { type Named, WorkspaceIds } from "./workspace-ids";

export type ErrorObject = components["schemas"]["ErrorObject"];

/** The API's error object (TA4.6) as one typed error: code, class and the support id to quote. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly errorClass: string;
  readonly supportId: string | undefined;
  readonly body: ErrorObject | undefined;
  /** A `429`'s or `503`'s wait from its `Retry-After` header, in seconds (TA4.6: never in `details`). */
  readonly retryAfterSeconds: number | undefined;

  constructor(status: number, body: ErrorObject | undefined, retryAfterSeconds?: number) {
    super(body?.message ?? `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = body?.code ?? "KRISHIV_UNKNOWN";
    this.errorClass = body?.class ?? "unknown";
    this.supportId = body?.support_id;
    this.body = body;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

/**
 * The `Retry-After` header as whole seconds from `now`: delay-seconds or an HTTP date. Undefined when absent,
 * unreadable or already past.
 */
export function retryAfterSeconds(value: string | null, now: number = Date.now()): number | undefined {
  if (value === null) return undefined;
  const text = value.trim();
  if (/^\d+$/.test(text)) {
    const seconds = Number(text);
    return seconds > 0 ? seconds : undefined;
  }
  const at = Date.parse(text);
  if (Number.isNaN(at)) return undefined;
  const seconds = Math.ceil((at - now) / 1000);
  return seconds > 0 ? seconds : undefined;
}

const MUTATING = new Set(["POST", "PUT", "PATCH", "DELETE"]);

function isErrorObject(v: unknown): v is ErrorObject {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  if (typeof o.code !== "string" || typeof o.message !== "string") return false;
  // The other text fields, when present, are text too: a body that breaks the shape is not taken at its word.
  return ["class", "support_id", "sqlstate", "hint"].every((k) => o[k] === undefined || typeof o[k] === "string");
}

/** Names the person a write is made for: the server refuses it with this class when somebody else is signed in. */
const EXPECTED_PERSON = "X-Krishiv-Expected-Person";
const OTHER_PERSON = "KRISHIV_OTHER_PERSON";

const consoleMiddleware = (ids: WorkspaceIds): Middleware => ({
  async onRequest({ request: built, schemaPath }) {
    // Before anything is waited for: whoever signs in meanwhile is not the one who asked. Signing in and out is for
    // nobody in particular.
    const writes = MUTATING.has(built.method) && !schemaPath.startsWith("/api/v1/auth/");
    const person = writes ? personKnown() : undefined;
    const request = await withServerIds(built, ids);
    request.headers.set("X-Krishiv-Csrf", "1");
    if (person !== undefined) request.headers.set(EXPECTED_PERSON, person);
    // A key the caller gives is kept: a retry of a write whose answer was lost sends the key of its first try.
    const keyed = MUTATING.has(request.method) && IDEMPOTENT_OPERATIONS.has(`${request.method} ${schemaPath}`);
    if (keyed && !request.headers.has("Idempotency-Key")) {
      request.headers.set("Idempotency-Key", crypto.randomUUID());
    }
    return request;
  },
  async onResponse({ request, response, schemaPath }) {
    const ofWorkspaces = schemaPath.startsWith("/api/v1/org/workspaces");
    if (response.ok) {
      if (ofWorkspaces && MUTATING.has(request.method)) ids.forget();
      return response;
    }
    if (response.status === 401) ids.forget();
    else if (response.status === 404 && schemaPath.includes("{ws}")) ids.notFound();
    const error = await toApiError(response);
    // Reading who it is now drops what the one before typed, and the page starts afresh.
    if (error.errorClass === OTHER_PERSON) void readPersonAgain();
    throw error;
  },
});

/** The volume of a files route: the catalog answers a volume's stored UUID, and these routes take its public id. */
const VOLUME = /^(\/api\/v1\/w\/[^/]+\/volumes\/)([^/:]+)/;

/**
 * `request` with the ids the server takes in its path: the workspace's for its name, and a volume's public one. A
 * request's URL cannot change, so a new one takes its parts.
 */
async function withServerIds(request: Request, ids: WorkspaceIds): Promise<Request> {
  const url = new URL(request.url);
  const named = await ids.inPath(url.pathname);
  const path = named.replace(VOLUME, (_, before: string, volume: string) => before + publicId("vol", volume));
  if (path === url.pathname) return request;
  url.pathname = path;
  // The body as bytes: a stream would need `duplex`, which HTTP/1 does not carry.
  const bytes = await request.arrayBuffer();
  return new Request(url, {
    method: request.method,
    headers: request.headers,
    body: bytes.byteLength > 0 ? bytes : undefined,
    credentials: request.credentials,
    signal: request.signal,
  });
}

/** The typed error of an error answer. */
export async function toApiError(response: Response): Promise<ApiError> {
  let parsed: unknown;
  try {
    parsed = await response.clone().json();
  } catch {
    parsed = undefined;
  }
  const inner = (parsed as { error?: unknown } | undefined)?.error;
  return new ApiError(
    response.status,
    isErrorObject(inner) ? inner : undefined,
    retryAfterSeconds(response.headers.get("Retry-After")),
  );
}

// TODO(UI-C, first list page): a list helper that follows `next_page_token`.

type ClientOptions = { baseUrl?: string; fetch?: typeof globalThis.fetch };

function build(options: ClientOptions) {
  const client = createClient<paths>({
    // The page's own origin; explicit, so a Request never depends on a relative URL resolving.
    baseUrl: options.baseUrl ?? globalThis.location?.origin ?? "",
    fetch: options.fetch ?? ((input: Request) => globalThis.fetch(input)),
    credentials: "same-origin",
  });
  const ids = new WorkspaceIds(async () => {
    const all: Named[] = [];
    let pageToken: string | undefined;
    do {
      const query = { page_size: "100", ...(pageToken === undefined ? {} : { page_token: pageToken }) };
      const page = body(await client.GET("/api/v1/org/workspaces", { params: { query } }));
      all.push(...page.items);
      pageToken = page.next_page_token ?? undefined;
    } while (pageToken);
    return all;
  });
  client.use(consoleMiddleware(ids));
  return { client, ids };
}

/** Builds the console's client; tests pass their own `fetch`. */
export function makeClient(options: ClientOptions = {}) {
  return build(options).client;
}

const shared = build({});

export const api = shared.client;

/** The ids the console's own client uses, for the paths it does not request itself: the stream and plain links. */
export const workspaceIds = shared.ids;

/** The body of an answer that has one; the middleware has already thrown on an error answer. */
export function body<T>(answer: { data?: T; response: Response }): T {
  if (answer.data === undefined) throw new ApiError(answer.response.status, undefined);
  return answer.data;
}

/**
 * The `If-Match` header naming the version a change is based on: the resource's `version` as its strong `ETag`,
 * quoted (`"7"`); the server refuses a bare number with `400 invalid_request`.
 */
export function ifMatch(version: number): { "If-Match": string } {
  return { "If-Match": `"${version}"` };
}

/** Whether the console's server answers at all, whatever it answers, within three seconds. */
export function serverAnswers(): Promise<boolean> {
  return fetch("/", { method: "HEAD", cache: "no-store", signal: AbortSignal.timeout(3000) }).then(
    () => true,
    () => false,
  );
}
