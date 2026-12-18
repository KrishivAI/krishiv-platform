// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The one module that calls `fetch` (ESLint refuses `fetch` and `EventSource` elsewhere). It adds the CSRF
// header a cookie session needs, an `Idempotency-Key` on the operations the document marks, and turns the
// error object into one typed error.
import createClient, { type Middleware } from "openapi-fetch";
import type { components, paths } from "./schema.gen";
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

/**
 * Operations the document marks as taking an `Idempotency-Key`: the writes that create something.
 * TODO(API0-3): read from the generated openapi.json's marks instead of this list.
 */
const IDEMPOTENT_OPERATIONS = new Set<string>([
  // The ones the console calls, as openapi.json marks them.
  "POST /api/v1/me/credentials/passkey:begin",
  "POST /api/v1/me/credentials/passkey:finish",
  "POST /api/v1/me/credentials/totp:begin",
  "POST /api/v1/me/credentials/totp:finish",
  "POST /api/v1/me/device-requests/{user_code}:approve",
  "POST /api/v1/me/device-requests/{user_code}:deny",
  "POST /api/v1/me/sessions:revoke-all",
  // UI-F's tokens. Not `password:change`, whatever the document marks: the server stores a fast hash of a keyed
  // body, and this one holds passwords; the console never repeats the request, so a key buys nothing.
  "POST /api/v1/me/tokens",
  // UI-F's people.
  "POST /api/v1/org/people",
  "POST /api/v1/org/people/{person}:deactivate",
  "POST /api/v1/org/people/{person}:reactivate",
  "POST /api/v1/org/people/{person}:reinvite",
  "POST /api/v1/org/people/{person}:reset-credentials",
  "POST /api/v1/org/people/{person}/sessions:revoke-all",
  "POST /api/v1/org/teams",
  "POST /api/v1/org/teams/{team}/members",
  // UI-F's service principals and their tokens.
  "POST /api/v1/org/service-principals",
  "POST /api/v1/org/service-principals/{service_principal}/tokens",
  // UI-F's identity providers.
  "POST /api/v1/org/oidc-providers",
  "POST /api/v1/org/oidc-providers/{provider}:test",
  // UI-F's workspace access.
  "POST /api/v1/w/{ws}/access:explain",
  "POST /api/v1/w/{ws}/grants",
  "POST /api/v1/w/{ws}/members",
  // UI-D's.
  "POST /api/v1/w/{ws}/computes",
  // UI-C's (BP4 statements).
  "POST /api/v1/w/{ws}/statements",
  "POST /api/v1/w/{ws}/samples:install",
  // The catalog pages' (draft shapes until served): an undrop restores one object, an upload
  // start, end or abort changes one file once (the files API requires the key on all three),
  // a move or a restore moves or restores once.
  "POST /api/v1/w/{ws}/objects/{id}:undrop",
  "POST /api/v1/w/{ws}/schemas/{sch}:undrop",
  "POST /api/v1/w/{ws}/catalogs/{cat}:undrop",
  "POST /api/v1/w/{ws}/volumes/{vol}/files:upload",
  "POST /api/v1/w/{ws}/volumes/{vol}/files:complete",
  "POST /api/v1/w/{ws}/volumes/{vol}/files:abort",
  "POST /api/v1/w/{ws}/volumes/{vol}/files/{path}:move",
  "POST /api/v1/w/{ws}/volumes/{vol}/files/{path}:restore",
  // External databases (draft shapes until served): each makes one thing.
  "POST /api/v1/w/{ws}/connections",
  "POST /api/v1/w/{ws}/catalogs",
]);

const MUTATING = new Set(["POST", "PUT", "PATCH", "DELETE"]);

function isErrorObject(v: unknown): v is ErrorObject {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  if (typeof o.code !== "string" || typeof o.message !== "string") return false;
  // The other text fields, when present, are text too: a body that breaks the shape is not taken at its word.
  return ["class", "support_id", "sqlstate", "hint"].every((k) => o[k] === undefined || typeof o[k] === "string");
}

const consoleMiddleware = (ids: WorkspaceIds): Middleware => ({
  async onRequest({ request: built, schemaPath }) {
    const request = await withWorkspaceId(built, ids);
    request.headers.set("X-Krishiv-Csrf", "1");
    if (MUTATING.has(request.method) && IDEMPOTENT_OPERATIONS.has(`${request.method} ${schemaPath}`)) {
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
    throw await toApiError(response);
  },
});

/** `request` with the workspace's id in its path. A request's URL cannot change, so a new one takes its parts. */
async function withWorkspaceId(request: Request, ids: WorkspaceIds): Promise<Request> {
  const url = new URL(request.url);
  const path = await ids.inPath(url.pathname);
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

async function toApiError(response: Response): Promise<ApiError> {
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

/**
 * Opens a server-sent event stream of the API for the one stream module (`events.ts`). A browser `EventSource`
 * cannot send `Last-Event-ID` on a reconnect it did not make itself, so the stream is a `fetch`. Throws
 * `ApiError` on an error answer.
 */
export async function openStream(
  path: string,
  options: { signal: AbortSignal; lastEventId?: string; fetch?: typeof globalThis.fetch; ids?: WorkspaceIds },
): Promise<ReadableStream<Uint8Array>> {
  const headers = new Headers({ Accept: "text/event-stream", "X-Krishiv-Csrf": "1" });
  if (options.lastEventId) headers.set("Last-Event-ID", options.lastEventId);
  const ids = options.ids ?? workspaceIds;
  const request = new Request(new URL(await ids.inPath(path), globalThis.location?.origin), {
    headers,
    credentials: "same-origin",
    signal: options.signal,
  });
  const response = await (options.fetch ?? globalThis.fetch)(request);
  if (response.status === 401) ids.forget();
  else if (response.status === 404) ids.notFound();
  if (!response.ok) throw await toApiError(response);
  if (!response.body) throw new ApiError(response.status, undefined);
  return response.body;
}

/**
 * A call to the data plane's small-file path with a ticket from `POST …/tickets`: the ticket is the only
 * credential, so the request carries no cookie and no CSRF header. The URL must be on the page's own origin (the
 * console's CSP allows no other). Throws `ApiError` on an error answer.
 */
export async function dataPlane(
  url: string,
  ticket: string,
  init: { method: "GET" | "PUT"; body?: string; headers?: Record<string, string> },
  options: { fetch?: typeof globalThis.fetch } = {},
): Promise<Response> {
  const target = new URL(url, globalThis.location?.origin);
  if (globalThis.location && target.origin !== globalThis.location.origin) throw new ApiError(0, undefined);
  const headers = new Headers(init.headers);
  headers.set("Authorization", `Ticket ${ticket}`);
  const request = new Request(target, {
    method: init.method,
    headers,
    body: init.body,
    credentials: "omit",
    cache: "no-store",
  });
  const response = await (options.fetch ?? globalThis.fetch)(request);
  if (!response.ok) throw await toApiError(response);
  return response;
}

/**
 * One part of a volume upload (the `files:upload` answer): `PUT` the bytes to the part's URL with
 * exactly its signed headers. The URL is the credential, so the request carries no cookie and no CSRF header. It
 * is on the store's public address, never the page's own origin; the console's policy header names that address in
 * `connect-src` (the server's configuration), so the browser refuses any other host. Here only
 * an `http(s)` URL without user info, and `https` on an `https` page (mixed content). `content-length` is the
 * browser's to set. Answers the response, whatever its status (the caller aborts the upload on a failure).
 */
export async function putPart(
  url: string,
  bytes: Blob,
  signed: readonly (readonly string[])[],
  options: { fetch?: typeof globalThis.fetch } = {},
): Promise<Response> {
  let target: URL;
  try {
    target = new URL(url);
  } catch {
    throw new ApiError(0, undefined);
  }
  const page = globalThis.location?.protocol;
  const allowed = page === "https:" ? ["https:"] : ["https:", "http:"];
  if (!allowed.includes(target.protocol) || target.username !== "" || target.password !== "") {
    throw new ApiError(0, undefined);
  }
  const headers = new Headers();
  for (const [name, value] of signed) {
    if (name !== undefined && value !== undefined && name.toLowerCase() !== "content-length") headers.set(name, value);
  }
  const request = new Request(target, { method: "PUT", headers, body: bytes, credentials: "omit", cache: "no-store" });
  return (options.fetch ?? globalThis.fetch)(request);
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
