// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The editor's file calls: a ticket for one file and one mode from `POST …/tickets` (kind `files`), then the data
// plane's small-file path on the console's origin with that ticket and no cookie. A read answers the bytes and the
// version token in `ETag`; a write sends the token as `If-Match` (or `If-None-Match: *` to create) and the bytes'
// SHA-256, which the store checks.
import { api, ApiError, body } from "#lib/api/client.ts";
import { dataPlane } from "#lib/api/data-plane.ts";
import { FilesNotServed, MY_FILES, type Written } from "./saved.ts";

async function ticket(ws: string, path: string, mode: "read" | "write") {
  return body(
    await api.POST("/api/v1/w/{ws}/tickets", {
      params: { path: { ws } },
      body: { kind: "files", volume: MY_FILES, path, mode },
    }),
  );
}

/** The quotes of an entity tag are not part of the token. */
const unquote = (etag: string | null) => (etag ?? "").replace(/^W\//, "").replace(/^"|"$/g, "");

/** A file of My files as text, with the token its next write sends. */
export async function readFile(ws: string, path: string): Promise<{ text: string; token: string }> {
  const t = await ticket(ws, path, "read");
  const res = await dataPlane(t.url, t.ticket, { method: "GET", headers: { Accept: "text/plain" } });
  return { text: await res.text(), token: unquote(res.headers.get("ETag")) };
}

/** The base64 SHA-256 of the UTF-8 text (`x-amz-checksum-sha256`). */
export async function sha256(text: string): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  let bin = "";
  for (const b of digest) bin += String.fromCharCode(b);
  return btoa(bin);
}

/** Writes `text` at `path` in My files; without `token`, a create that a file already there refuses. */
export async function writeFile(ws: string, path: string, text: string, token: string | undefined): Promise<Written> {
  // A 404 on the ticket route is the server without files (0.1), not a missing file: the data plane answers that.
  const t = await ticket(ws, path, "write").catch((e: unknown) => {
    throw e instanceof ApiError && e.status === 404 ? new FilesNotServed() : e;
  });
  const res = await dataPlane(t.url, t.ticket, {
    method: "PUT",
    body: text,
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
      "x-amz-checksum-sha256": await sha256(text),
      ...(token === undefined ? { "If-None-Match": "*" } : { "If-Match": `"${token}"` }),
    },
  });
  const w = (await res.json()) as Written;
  return { path: w.path, version_token: w.version_token };
}
