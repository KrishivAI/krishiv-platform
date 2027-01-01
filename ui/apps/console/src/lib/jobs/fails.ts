// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a step does when it fails, and how long it may take: the usual answers of the job editor's lists.
import * as em from "#lib/i18n/gen/jobs-edit.ts";
import { DEFAULT_BACKOFF, type TaskKind, type TaskValues } from "./form.ts";
import { longText } from "./when.ts";

type Tries = Pick<TaskValues, "retries" | "backoff">;

/** The tries as one value: "0", or "1/60" for once more after a minute. */
export function triesOf(t: Tries): string {
  const n = t.retries.trim();
  return n === "0" ? "0" : `${n}/${t.backoff.trim() || String(DEFAULT_BACKOFF)}`;
}

/** The fields a chosen value sets. The wait of "do not try again" says nothing, so the typed one stays. */
export function triesFrom(value: string): Partial<Tries> {
  const [retries = "0", backoff] = value.split("/");
  return backoff === undefined ? { retries } : { retries, backoff };
}

export const triesOptions = (): [string, string][] => [
  ["0", em.failsStop()],
  ["1/60", em.failsOnce()],
  ["3/60", em.failsThrice()],
];

/** Minutes, as the form holds them. Without one the server stops a step after an hour (`DEFAULT_TIMEOUT`), but an
 * ingest never. */
export const limitOptions = (locale: string, kind: TaskKind): [string, string][] => [
  ["", kind === "ingest" ? em.stopNever() : em.stopUsual()],
  ...[10, 60, 360, 1440].map((min): [string, string] => [String(min), longText(min * 60_000, locale)]),
];
