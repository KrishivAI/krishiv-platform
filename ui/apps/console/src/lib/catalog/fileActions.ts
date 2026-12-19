// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a volume's Files tab does to a file that is there, on the files API's draft shapes: move or rename it (or a
// folder), delete it, put back one of its versions, and bring back a file deleted at a path. Each change names the
// version the person saw (`if_version`), so a file written meanwhile is refused, never overwritten.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";
import type { FileEntry } from "./files.ts";

export type FileVersionEntry = components["schemas"]["FileVersionEntry"];
export type DeletedFile = components["schemas"]["DeletedFile"];
export type MoveAnswer = components["schemas"]["MoveAnswer"];
export type DeleteAnswer = components["schemas"]["DeleteAnswer"];

/** The last part of a path; a folder's without its `/`. */
export const baseName = (path: string) => path.replace(/\/$/, "").split("/").at(-1) ?? path;

/**
 * Where a move goes, from what was typed, without the spaces around it: a path from the volume's root, with or without a leading `/`. A folder
 * (`from` ends in `/`) goes to a path that ends in `/`; a file typed to a folder (`raw/`) keeps its name there.
 * `undefined` when there is nothing to do: no path, or the one it has.
 */
export function moveTarget(from: string, typed: string): string | undefined {
  const path = typed.trim();
  if (path === "") return undefined;
  let to = path.replace(/^\/+/, "");
  if (from.endsWith("/")) {
    if (to === "") return undefined;
    if (!to.endsWith("/")) to += "/";
  } else if (to === "" || to.endsWith("/")) to += baseName(from);
  return to === from ? undefined : to;
}

/** Moves the file `path`, still at `ifVersion`, or with both paths ending in `/` every file of the folder. */
export const moveFile = async (
  ws: string,
  vol: string,
  path: string,
  to: string,
  ifVersion?: string,
): Promise<MoveAnswer> =>
  body(
    await api.POST("/api/v1/w/{ws}/volumes/{vol}/files/{path}:move", {
      params: { path: { ws, vol, path } },
      body: { to, ...(ifVersion === undefined ? {} : { if_version: ifVersion }) },
    }),
  );

/** Deletes the file if it is still the version the person saw; the answer's `version` is what an undelete names. */
export const deleteFile = async (ws: string, vol: string, file: FileEntry): Promise<DeleteAnswer> =>
  body(
    await api.DELETE("/api/v1/w/{ws}/volumes/{vol}/files/{path}", {
      params: { path: { ws, vol, path: file.path }, query: { if_version: file.version } },
    }),
  );

/** The versions of the live file at `path` or, with `deleted`, the files deleted there; newest first. */
export const versionsQuery = (ws: string, vol: string, path: string, which: "live" | "deleted") => ({
  queryKey: keys.fileVersions(ws, vol, path, which),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) => versionsPage(ws, vol, path, which, pageParam),
});

const versionsPage = async (ws: string, vol: string, path: string, which: "live" | "deleted", pageToken?: string) =>
  body(
    await api.GET("/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions", {
      params: {
        path: { ws, vol, path },
        query: { deleted: which === "deleted" ? "true" : undefined, page_token: pageToken },
      },
    }),
  );

/** Makes `version`'s bytes the file's current version again: the one it has now stays among its versions. */
export const restoreVersion = async (ws: string, vol: string, file: FileEntry, version: string): Promise<FileEntry> =>
  body(
    await api.POST("/api/v1/w/{ws}/volumes/{vol}/files/{path}:restore", {
      params: { path: { ws, vol, path: file.path } },
      body: { version, if_version: file.version },
    }),
  );

/** A deleted file none of whose versions are held: the volume's storage keeps none, or their time is over. */
export class NothingHeld extends Error {
  constructor() {
    super("no version of the deleted file is held");
    this.name = "NothingHeld";
  }
}

/** Brings a deleted file back at its path with its newest version. */
export async function bringBack(ws: string, vol: string, path: string, gone: DeletedFile): Promise<FileEntry> {
  const newest = gone.versions[0];
  if (newest === undefined) throw new NothingHeld();
  return body(
    await api.POST("/api/v1/w/{ws}/volumes/{vol}/files/{path}:restore", {
      params: { path: { ws, vol, path } },
      body: { version: newest.version, if_version: gone.version, file_id: gone.file_id },
    }),
  );
}

/**
 * Undoes a delete: the deleted files of the path are read at the click, for the versions still held then. The one
 * just deleted is on the first page (the newest delete first) unless others went there since.
 */
export async function undoDelete(ws: string, vol: string, path: string, answer: DeleteAnswer): Promise<FileEntry> {
  let token: string | undefined;
  do {
    const page = await versionsPage(ws, vol, path, "deleted", token);
    const gone = page.deleted?.find((d) => d.file_id === answer.file_id && d.version === answer.version);
    if (gone !== undefined) return bringBack(ws, vol, path, gone);
    token = page.next_page_token ?? undefined;
  } while (token !== undefined);
  throw new NothingHeld();
}

/**
 * Whether a change was refused because the file is no longer at the version it named. Only then may a dialog go on
 * from the newer version; after any other error the person has not been told of one.
 */
export const fileChanged = (e: unknown): boolean =>
  e instanceof ApiError && e.status === 409 && [e.errorClass, e.code].includes("KRISHIV_FILE_CHANGED");

/** The server's own sentence with its hint, which say what to do about a refused file change. */
export function refusal(e: unknown): string {
  if (!(e instanceof ApiError)) return e instanceof Error ? e.message : String(e);
  return e.body?.hint ? `${e.message} ${e.body.hint}` : e.message;
}
