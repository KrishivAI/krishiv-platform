// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A whole result as a file. Only Downloads.svelte imports this, so it stays out of the SQL editor's first load.

/** The files a whole result downloads as. */
export const DOWNLOAD_FORMATS = ["csv", "parquet"] as const;
export type DownloadFormat = (typeof DOWNLOAD_FORMATS)[number];

/**
 * The whole result as one file: the rows path with `download`. A plain same-origin link while the rows go
 * through `platformd` (BP4, the cookie's `/api/` path), so the browser writes the file to disk as it arrives and the
 * tab never holds the result; `platformd` audits `result.download`. The server answers it for a succeeded statement
 * only. `workspace` is the id (`workspaceIdQuery`); no link until it is known.
 */
export function downloadHref(
  workspace: string | undefined,
  statement: string,
  format: DownloadFormat,
): string | undefined {
  if (workspace === undefined) return undefined;
  return `/api/v1/w/${encodeURIComponent(workspace)}/statements/${encodeURIComponent(statement)}/result?download=${format}`;
}

/** The download's file name: the query file's name with the format's extension, or "result" for a new query. */
export function downloadName(file: string | undefined, format: DownloadFormat): string {
  const name = file ? file.slice(file.lastIndexOf("/") + 1).replace(/\.sql$/i, "") : "";
  return `${name.trim() === "" ? "result" : name}.${format}`;
}
