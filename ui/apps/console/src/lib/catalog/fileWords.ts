// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the pages say about a file's path and about an upload that stopped, in one place for all that write files.
import { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/files.ts";
import { pathProblem } from "./fileActions.ts";
import { UploadFailed } from "./files.ts";

const PATH: Record<NonNullable<ReturnType<typeof pathProblem>>, () => string> = {
  empty: m.filesPathEmpty,
  dots: m.filesPathDots,
  characters: m.filesPathCharacters,
  reserved: m.filesPathReserved,
  long: m.filesPathLong,
};

/** What is wrong with a path in a volume, if anything. */
export function pathWords(path: string): string | undefined {
  const problem = pathProblem(path);
  return problem && PATH[problem]();
}

/** Why an upload stopped. */
export function uploadWords(e: unknown): string {
  if (!(e instanceof UploadFailed)) return m.filesFailedPart();
  switch (e.step) {
    case "too_large":
      return m.filesFailedTooLarge();
    case "insecure":
      return m.filesFailedInsecure();
    case "start":
      return e.error instanceof ApiError ? e.error.message : m.filesFailedStart();
    case "part":
      return e.status === undefined ? m.filesFailedPart() : m.filesFailedPartStatus({ status: e.status });
    case "no_etag":
      return m.filesFailedNoEtag();
    default:
      return e.error instanceof ApiError ? e.error.message : m.filesFailedComplete();
  }
}
