// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A new notebook: an `.ipynb` with one empty SQL cell, written as any upload to a volume is.
import { uploadFile, UploadFailed, type FileEntry, type UploadOptions } from "#lib/catalog/files.ts";
import { newCell, serializeNotebook } from "./model.ts";

/** The path a typed name stands for: folders are kept, and `.ipynb` is added where it is missing. */
export function notebookPath(typed: string): string | undefined {
  const name = typed.trim().replace(/^\/+/, "");
  if (name === "" || /^\.ipynb$/i.test(name)) return undefined;
  return name.endsWith("/") || /[^/]\.ipynb$/i.test(name) ? name : `${name}.ipynb`;
}

/** The bytes of a new notebook. */
export const emptyNotebook = (): string => serializeNotebook({ cells: [newCell([], "sql")], metadata: {} });

/** Makes the file; a file already at `path` refuses it. */
export const createNotebook = (ws: string, vol: string, path: string, options?: UploadOptions): Promise<FileEntry> =>
  uploadFile(ws, vol, path, new Blob([emptyNotebook()], { type: "application/x-ipynb+json" }), options);

/** Whether another file is at the path. */
export const nameTaken = (e: unknown): boolean => e instanceof UploadFailed && e.status === 409;
