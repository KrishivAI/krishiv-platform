// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The upload's own request, apart from client.ts: every page loads that module, and only an upload needs this one.
import { ApiError } from "./client.ts";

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
  options: { fetch?: typeof globalThis.fetch | undefined; signal?: AbortSignal | undefined } = {},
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
  const request = new Request(target, {
    method: "PUT",
    headers,
    body: bytes,
    credentials: "omit",
    cache: "no-store",
    signal: options.signal ?? null,
  });
  return (options.fetch ?? globalThis.fetch)(request);
}
