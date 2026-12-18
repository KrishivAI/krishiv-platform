// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The calls to the data plane, which take a ticket in place of the cookie session: files and the notebook relay.
// Apart from `client.ts`, which every page loads, because only the editor and the notebook make them.
import { ApiError, toApiError } from "./client.ts";

/**
 * A call to the data plane's small-file path with a ticket from `POST …/tickets`: the ticket is the only
 * credential, so the request carries no cookie and no CSRF header. The URL must be on the page's own origin (the
 * console's CSP allows no other). Throws `ApiError` on an error answer.
 */
export async function dataPlane(
  url: string,
  ticket: string,
  init: { method: "GET" | "PUT" | "POST" | "DELETE"; body?: string; headers?: Record<string, string> },
  options: { fetch?: typeof globalThis.fetch; scheme?: "Ticket" | "Bearer" } = {},
): Promise<Response> {
  const target = new URL(url, globalThis.location?.origin);
  if (globalThis.location && target.origin !== globalThis.location.origin) throw new ApiError(0, undefined);
  const headers = new Headers(init.headers);
  // Files tickets are `Ticket`; the notebook relay's are `Bearer`.
  headers.set("Authorization", `${options.scheme ?? "Ticket"} ${ticket}`);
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
 * Opens a data-plane socket (the notebook's kernel socket) on the console's own origin
 * only. Its ticket is the first message the caller sends, never in the address and never a cookie.
 */
export function dataPlaneSocket(url: string, protocol: string): WebSocket {
  const target = new URL(url, globalThis.location?.origin);
  if (globalThis.location && target.host !== globalThis.location.host) throw new ApiError(0, undefined);
  return new WebSocket(target, protocol);
}
