// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A volume's Files tab on the files API: one level by prefix (`delimiter=/`: the server's folders and files), and an upload as it
// plans it: the console declares each part's size and SHA-256, `PUT`s each part to its own URL (the store's public
// address, which the policy header's `connect-src` names) with exactly the headers given and no cookie, then
// `:complete` with each part's `ETag`. The URLs end before a large file is sent over a slow line, so a part refused
// or left without an answer asks the open upload for new ones and goes on; anything that fails sends `:abort`, so
// nothing of the upload stays.
import { api, ApiError, body } from "#lib/api/client.ts";
import { putPart } from "#lib/api/part.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import { nameParts } from "#lib/catalog/objects.ts";

export type FileEntry = components["schemas"]["FileEntry"];
export type UploadPart = components["schemas"]["UploadPart"];
export type UploadAnswer = components["schemas"]["UploadAnswer"];
export type CompletedPart = components["schemas"]["CompletedPart"];

const MIB = 1024 * 1024;
/** the files API's limits (`uploads.rs`): at most 1,000 parts, each but the last at least 5 MiB, at most 5 GB a file. */
export const MAX_PARTS = 1000;
export const MIN_PART_BYTES = 5 * MIB;
export const MAX_FILE_BYTES = 5 * 1000 * 1000 * 1000;
/** The console's part size before a large file needs bigger ones to stay within 1,000 parts. */
export const PART_BYTES = 8 * MIB;
/** The most files one upload form takes at once (the console's 100-files form). */
export const MAX_FILES_AT_ONCE = 100;

export const filesQuery = (ws: string, vol: string, prefix: string) => ({
  queryKey: keys.files(ws, vol, prefix),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/volumes/{vol}/files", {
        params: {
          path: { ws, vol },
          query: { prefix: prefix || undefined, delimiter: "/", page_size: 200, page_token: pageParam },
        },
      }),
    ),
});

export type FileRead = components["schemas"]["FileRead"];

/** Why a download did not start: the volume's store hands out no links (a folder store), or the request failed. */
export class DownloadFailed extends Error {
  constructor(
    readonly reason: "folder_store" | "bad_url" | "request",
    readonly error?: unknown,
  ) {
    super(reason);
    this.name = "DownloadFailed";
  }
}

/**
 * A download link for the file at `path` (the files API's `read_file`): `{path}` goes as one percent-encoded
 * segment (`raw%2Fa.csv`), and the answer's `url` is the store's, opened with no credentials; the store sends it
 * as a download for at most 15 minutes, so it is asked for at each click, never kept. Only an `http(s)` address is
 * followed, and only `https` from an `https` page.
 */
export async function downloadUrl(ws: string, vol: string, path: string): Promise<string> {
  let read: FileRead;
  try {
    read = body(await api.GET("/api/v1/w/{ws}/volumes/{vol}/files/{path}", { params: { path: { ws, vol, path } } }));
  } catch (e) {
    // The refusal's name is in `class`; its `code` is the general `not_ready`.
    if (e instanceof ApiError && e.errorClass === "KRISHIV_FILE_URL_UNAVAILABLE") {
      throw new DownloadFailed("folder_store", e);
    }
    throw new DownloadFailed("request", e);
  }
  let url: URL;
  try {
    url = new URL(read.url);
  } catch {
    throw new DownloadFailed("bad_url");
  }
  // From an `https` page only `https`: the browser blocks or warns about the rest.
  const allowed = globalThis.location?.protocol === "https:" ? ["https:"] : ["https:", "http:"];
  if (!allowed.includes(url.protocol)) throw new DownloadFailed("bad_url");
  return url.href;
}

/**
 * One level under `prefix` (ending in `/`, or empty for the volume's root) from the loaded `delimiter=/` pages: the
 * folders' names (the server's paths less the prefix and the final `/`), then the files directly in it. Folders and
 * files page together in byte order, so a later folder shows once its page is loaded. Anything not under the prefix
 * or deeper than one level is left out.
 */
export function levelOf(
  pages: readonly { files: readonly FileEntry[]; folders?: readonly string[] }[],
  prefix: string,
  starts = "",
): { folders: string[]; files: FileEntry[] } {
  const folders = new Set<string>();
  const here: FileEntry[] = [];
  for (const page of pages) {
    for (const path of page.folders ?? []) {
      if (!path.startsWith(prefix) || !path.endsWith("/")) continue;
      const name = path.slice(prefix.length, -1);
      if (name !== "" && !name.includes("/") && name.startsWith(starts)) folders.add(name);
    }
    for (const f of page.files) {
      if (f.path.startsWith(prefix + starts) && !f.path.slice(prefix.length).includes("/")) here.push(f);
    }
  }
  return { folders: [...folders].sort(), files: here };
}

/** The folder a listing's prefix looks in: `raw/` for `raw/` and for `raw/ord`, the names there that start so. */
export const folderOf = (prefix: string): string => prefix.slice(0, prefix.lastIndexOf("/") + 1);

/**
 * The path a job or a query names a file or folder of the volume by (`/Volumes/<catalog>/<schema>/<volume>/<path>`).
 * The form has no escape, so a volume with a `/` in its name has none.
 */
export function volumePath(fullName: string, path: string): string | undefined {
  const parts = nameParts(fullName);
  if (parts.some((p) => p.includes("/"))) return undefined;
  return `/Volumes/${parts.join("/")}${path === "" ? "" : `/${path}`}`;
}

/** The prefix's parts for the breadcrumb: each with the prefix that opens it. */
export function crumbs(prefix: string): { name: string; prefix: string }[] {
  const parts = prefix.split("/").filter((p) => p !== "");
  return parts.map((name, i) => ({ name, prefix: parts.slice(0, i + 1).join("/") + "/" }));
}

/** A prefix from the address: no leading slash, a trailing one, no empty or dot segments; "" for the root. */
export function cleanPrefix(raw: string | null): string {
  const parts = (raw ?? "").split("/").filter((p) => p !== "" && p !== "." && p !== "..");
  return parts.length === 0 ? "" : parts.join("/") + "/";
}

/**
 * The parts' sizes for a file of `size` bytes: `PART_BYTES` each, bigger (whole MiB) when 1,000 parts of that would
 * not hold it; the last part takes the rest. An empty file is one empty part. `undefined` past `MAX_FILE_BYTES`.
 */
export function partSizes(size: number): number[] | undefined {
  if (!Number.isSafeInteger(size) || size < 0 || size > MAX_FILE_BYTES) return undefined;
  if (size === 0) return [0];
  const per = Math.max(PART_BYTES, Math.ceil(size / MAX_PARTS / MIB) * MIB);
  const out: number[] = [];
  for (let at = 0; at < size; at += per) out.push(Math.min(per, size - at));
  return out;
}

/** SHA-256 of the bytes, base64, as the server checks each part. */
export async function sha256Base64(bytes: ArrayBuffer): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  let s = "";
  for (const b of digest) s += String.fromCharCode(b);
  return btoa(s);
}

/**
 * Why an upload stopped: the API's error, a part's PUT status, a part answered without a readable `ETag` (the
 * store's CORS rules do not expose it), a file over the limit, a page without the browser's SHA-256 (plain http), or
 * the person's own "Stop".
 */
export class UploadFailed extends Error {
  constructor(
    readonly step: "too_large" | "insecure" | "start" | "part" | "no_etag" | "complete" | "stopped",
    readonly error?: unknown,
    readonly status?: number,
  ) {
    super(`upload failed at ${step}`);
  }
}

export interface UploadOptions {
  /** Called after each part is hashed, with the bytes read so far: a large file takes a while before the first `PUT`. */
  onCheck?: (checked: number) => void;
  /** Called after each part is stored, with the bytes sent so far. */
  onProgress?: (sent: number) => void;
  /** Called when every byte is there and the file is being made: from now on it cannot be stopped. */
  onComplete?: () => void;
  /** Replace the file at path only if it is still this version (absent: a new file). */
  ifVersion?: string;
  /** Stops the upload while its bytes are checked and sent. Once they are all there, the file is made and it is too late. */
  signal?: AbortSignal;
  /** The `fetch` for the part `PUT`s (tests). */
  fetchPart?: typeof globalThis.fetch;
}

/**
 * Uploads `file` to `path` in volume `vol`: plan (sizes, SHA-256s), `files:upload`, one `PUT` a part to its URL
 * with its headers and `credentials: "omit"`, then `files:complete` with each part's `ETag` as the store sent it
 * (quotes kept). A failed part, a missing `ETag` or a failed complete sends `files:abort` (its own failure is not
 * reported over the first one). Answers the completed file.
 */
export async function uploadFile(
  ws: string,
  vol: string,
  path: string,
  file: Blob,
  options: UploadOptions = {},
): Promise<FileEntry> {
  const sizes = partSizes(file.size);
  if (sizes === undefined) throw new UploadFailed("too_large");
  // Only a secure context (https or localhost) has it.
  if (globalThis.crypto?.subtle === undefined) throw new UploadFailed("insecure");
  const stopped = () => options.signal?.aborted ?? false;
  const parts: UploadPart[] = [];
  let at = 0;
  for (const [i, size] of sizes.entries()) {
    if (stopped()) throw new UploadFailed("stopped");
    parts.push({ number: i + 1, size, sha256: await sha256Base64(await file.slice(at, at + size).arrayBuffer()) });
    at += size;
    options.onCheck?.(at);
  }
  if (stopped()) throw new UploadFailed("stopped");
  let started: UploadAnswer;
  try {
    started = body(
      await api.POST("/api/v1/w/{ws}/volumes/{vol}/files:upload", {
        params: { path: { ws, vol } },
        body: { path, size: file.size, parts, ...(options.ifVersion ? { if_version: options.ifVersion } : {}) },
      }),
    );
  } catch (e) {
    throw new UploadFailed("start", e, e instanceof ApiError ? e.status : undefined);
  }
  const handle = started.handle;
  const abort = async () => {
    try {
      await api.POST("/api/v1/w/{ws}/volumes/{vol}/files:abort", { params: { path: { ws, vol } }, body: { handle } });
    } catch {
      // The first failure is the one to show; housekeeping aborts a handle left behind after 24 h.
    }
  };
  const stored: CompletedPart[] = [];
  let urls = started.parts;
  /** `PUT`s one part to its present URL. */
  const put = async (number: number, bytes: Blob) => {
    const url = urls.find((p) => p.number === number);
    if (url === undefined) throw new Error(`no URL for part ${number}`);
    return putPart(url.url, bytes, url.headers, { fetch: options.fetchPart, signal: options.signal });
  };
  let from = 0;
  for (const part of parts) {
    if (stopped()) {
      await abort();
      throw new UploadFailed("stopped");
    }
    const bytes = file.slice(from, from + part.size);
    let res: Response | undefined;
    let held: CompletedPart | undefined;
    try {
      // `fetch` fails with a TypeError when there is no answer to read: a store that refuses a large part may close the
      // connection while the bytes are still being sent.
      res = await put(part.number, bytes).catch((e: unknown) => {
        if (e instanceof TypeError) return undefined;
        throw e;
      });
      // 403: the part URLs' time is over (they are all signed at the start). Once a part, for new ones.
      if (res === undefined || res.status === 403) {
        const open = body(
          await api.GET("/api/v1/w/{ws}/volumes/{vol}/uploads/{handle}", { params: { path: { ws, vol, handle } } }),
        );
        urls = open.missing;
        // Stored after all: only the answer was lost.
        held = open.stored.find((p) => p.number === part.number);
        if (held === undefined) res = await put(part.number, bytes);
      }
    } catch (e) {
      await abort();
      throw stopped() ? new UploadFailed("stopped") : new UploadFailed("part", e);
    }
    if (held === undefined) {
      if (!res?.ok) {
        await abort();
        throw new UploadFailed("part", undefined, res?.status);
      }
      const etag = res.headers.get("etag");
      if (etag === null || etag === "") {
        await abort();
        throw new UploadFailed("no_etag");
      }
      held = { number: part.number, etag };
    }
    stored.push(held);
    from += part.size;
    options.onProgress?.(from);
  }
  // Stopped while the last part's answer was read or looked for: from `:complete` on the file is there.
  if (stopped()) {
    await abort();
    throw new UploadFailed("stopped");
  }
  options.onComplete?.();
  try {
    return body(
      await api.POST("/api/v1/w/{ws}/volumes/{vol}/files:complete", {
        params: { path: { ws, vol } },
        body: { handle, parts: stored },
      }),
    );
  } catch (e) {
    await abort();
    throw new UploadFailed("complete", e, e instanceof ApiError ? e.status : undefined);
  }
}
