// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a volume's Files tab does to a file that is there, on the files API: move or rename it (or a
// folder), delete it, put back one of its versions, and bring back a file deleted at a path. Each change names the
// version the person saw (`if_version`), so a file written meanwhile is refused, never overwritten.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "./keys.ts";
import { filesQuery, levelOf, type FileEntry } from "./files.ts";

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

/** The first folders of a volume that are the platform's own (`path.rs`), and the most bytes a path has. */
const RESERVED_FOLDERS = [".staging", ".versions"];
const MAX_PATH_BYTES = 512;

/** What the server would refuse in a path, by its own rules (`path.rs`), so that it is said while typing. */
export function pathProblem(to: string): "empty" | "dots" | "characters" | "reserved" | "long" | undefined {
  const path = to.replace(/\/$/, "");
  const parts = path.split("/");
  if (parts.some((p) => p === "." || p === "..")) return "dots";
  if (parts.includes("")) return "empty";
  if (/[\\\p{Cc}]/u.test(path)) return "characters";
  if (RESERVED_FOLDERS.includes(parts[0] ?? "")) return "reserved";
  return new TextEncoder().encode(path).length > MAX_PATH_BYTES ? "long" : undefined;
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

/** A folder's move in parts that ended early: `moved` files are at their new path. No `cause`: it was told to stop. */
export class MoveStopped extends Error {
  constructor(
    readonly moved: number,
    cause?: unknown,
  ) {
    super("the folder's move stopped", { cause });
    this.name = "MoveStopped";
  }
}

/**
 * Moves every file of a folder, in one call when the server takes it whole (at most 1,000 files). A larger folder goes
 * in parts: its own files one by one, each at the version just listed, then each sub-folder the same way. `onmoved` has
 * the files moved so far; `goOn` is asked before each call. The answer is the number of files moved.
 *
 * The same move again goes on from where it stopped, since what was moved has left the folder. That is not so when a
 * sub-folder's new place holds the folder itself (`a/b/` to `a/`, with an `a/b/b/`): such a folder is not taken apart.
 */
export async function moveFolder(
  ws: string,
  vol: string,
  from: string,
  to: string,
  onmoved: (files: number) => void = () => undefined,
  goOn: () => boolean = () => true,
): Promise<number> {
  let moved = 0;
  const one = async (path: string, there: string, version?: string) => {
    if (!goOn()) throw new MoveStopped(moved);
    moved += (await moveFile(ws, vol, path, there, version)).moved;
    onmoved(moved);
  };
  const folder = async (path: string, there: string): Promise<void> => {
    try {
      return await one(path, there);
    } catch (e) {
      if (!isRefusal(e, "KRISHIV_FOLDER_TOO_LARGE_TO_MOVE")) throw e;
      const level = await wholeLevel(ws, vol, path);
      if (level.folders.some((f) => from.startsWith(`${there}${f}/`))) throw e;
      for (const f of level.files) await one(f.path, there + f.path.slice(path.length), f.version);
      for (const f of level.folders) await folder(`${path}${f}/`, `${there}${f}/`);
    }
  };
  try {
    await folder(from, to);
  } catch (e) {
    throw moved === 0 || e instanceof MoveStopped ? e : new MoveStopped(moved, e);
  }
  return moved;
}

/** Every page of one folder. */
async function wholeLevel(ws: string, vol: string, prefix: string) {
  const { queryFn, getNextPageParam } = filesQuery(ws, vol, prefix);
  const pages: Awaited<ReturnType<typeof queryFn>>[] = [];
  let pageParam: string | undefined;
  do {
    const page = await queryFn({ pageParam });
    pages.push(page);
    pageParam = getNextPageParam(page);
  } while (pageParam !== undefined);
  return levelOf(pages, prefix);
}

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

/** How long an Undo tries, from its click, while the storage is still at the delete; the wait doubles up to 2 s. */
export const UNDO_FOR_MS = 10_000;
const FIRST_WAIT_MS = 250;
const LONGEST_WAIT_MS = 2000;

async function whileBusy<T>(until: number, ask: () => Promise<T>): Promise<T> {
  for (let wait = FIRST_WAIT_MS; ; wait = Math.min(wait * 2, LONGEST_WAIT_MS)) {
    try {
      return await ask();
    } catch (e) {
      const left = until - Date.now();
      if (!isRefusal(e, "KRISHIV_FILE_BUSY") || left <= 0) throw e;
      await new Promise((done) => setTimeout(done, Math.min(wait, left)));
    }
  }
}

/**
 * Undoes a delete: the deleted files of the path are read at the click, for the versions still held then. The one
 * just deleted is on the first page (the newest delete first) unless others went there since. While the server says
 * that the file is busy, it is asked again for up to `UNDO_FOR_MS`.
 */
export async function undoDelete(ws: string, vol: string, path: string, answer: DeleteAnswer): Promise<FileEntry> {
  const until = Date.now() + UNDO_FOR_MS;
  let token: string | undefined;
  do {
    const page = await versionsPage(ws, vol, path, "deleted", token);
    const gone = page.deleted?.find((d) => d.file_id === answer.file_id && d.version === answer.version);
    if (gone !== undefined) return whileBusy(until, () => bringBack(ws, vol, path, gone));
    token = page.next_page_token ?? undefined;
  } while (token !== undefined);
  throw new NothingHeld();
}

/**
 * Whether a change was refused because the file is no longer at the version it named. Only then may a dialog go on
 * from the newer version; after any other error the person has not been told of one.
 */
export const fileChanged = (e: unknown): boolean =>
  e instanceof ApiError && e.status === 409 && isRefusal(e, "KRISHIV_FILE_CHANGED");

/** Whether a move was refused because another file is at the new path, a refusal of the same class as a changed file. */
export const pathTaken = (e: unknown): boolean =>
  fileChanged(e) && e instanceof ApiError && "taken" in (e.body?.details ?? {});

/** Whether the server refused with one of these names, as the error's class or its code. */
export const isRefusal = (e: unknown, ...names: string[]): boolean =>
  e instanceof ApiError && names.some((name) => name === e.errorClass || name === e.code);

/** The server's own sentence with its hint, which say what to do about a refused file change. */
export function refusal(e: unknown): string {
  if (!(e instanceof ApiError)) return e instanceof Error ? e.message : String(e);
  return e.body?.hint ? `${e.message} ${e.body.hint}` : e.message;
}
