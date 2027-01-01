// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a PostgreSQL source needs before its changes can be read: the answers that the setup script and the setup check
// share, and what a check found.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/livechanges.ts";
import { serverProblems } from "./connection-values.ts";
import type { Problems } from "./connectors.ts";
import { untilEnded } from "./external.ts";
import { readTables } from "./slots.ts";

export type CheckRequest = components["schemas"]["CdcCheckRequest"];

/** The answers as typed; they stay between a script and a check, and between two of either. */
export interface SourceAnswers {
  tables: string;
  publicationName: string;
  publication: NonNullable<CheckRequest["publication"]>;
  service: NonNullable<CheckRequest["service"]>;
}
export const newAnswers = (): SourceAnswers => ({
  tables: "",
  publicationName: "krishiv",
  publication: "provided",
  service: "self_managed",
});

export interface Finding {
  code: string;
  /** What must be fixed, what to look at, what to know. */
  severity: "refuse" | "warn" | "note";
  message: string;
  fix?: string;
}
export interface SourceCheck {
  passes: boolean;
  /** The worst first, each kind in the server's order: the server, the publication, the tables. */
  findings: Finding[];
  /** SQL that puts the missing tables into the publication. */
  addTables?: string;
}

/** Whether the source is ready, in one line. */
export function verdict(c: SourceCheck): string {
  if (c.passes) return m.ready();
  const count = c.findings.filter((f) => f.severity === "refuse").length;
  return count > 0 ? m.notReady({ count }) : m.notReadyPlain();
}

const text = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);
const RANK = { refuse: 0, warn: 1, note: 2 } as const;

/** The result of a check from its operation's `progress`, or undefined when that is something else. */
export function readCheck(progress: unknown): SourceCheck | undefined {
  const p = (progress ?? {}) as { passes?: unknown; findings?: unknown; add_tables?: unknown };
  if (typeof p.passes !== "boolean" || !Array.isArray(p.findings)) return undefined;
  const findings = (p.findings as Record<string, unknown>[]).flatMap((f): Finding[] => {
    const message = text(f.message);
    if (message === undefined) return [];
    const fix = text(f.fix);
    // A severity this console does not know is shown as something to look at; `passes` decides.
    const severity = f.severity === "refuse" || f.severity === "note" ? f.severity : "warn";
    return [{ code: text(f.code) ?? "", severity, message, ...(fix ? { fix } : {}) }];
  });
  const addTables = text(p.add_tables);
  return {
    passes: p.passes,
    findings: findings.sort((a, b) => RANK[a.severity] - RANK[b.severity]),
    ...(addTables ? { addTables } : {}),
  };
}

/**
 * Checks the source against the answers. `started` runs once the server took the question: what is wrong after that is
 * about the source and not about an answer. Undefined when the check has not ended in its time.
 */
export async function checkSource(
  ws: string,
  con: string,
  request: CheckRequest,
  signal: AbortSignal,
  started?: () => void,
  pauseMs?: number,
): Promise<SourceCheck | undefined> {
  const op = body(
    await api.POST("/api/v1/w/{ws}/connections/{con}:cdc-check", {
      params: { path: { ws, con } },
      body: request,
      signal,
    }),
  );
  started?.();
  const ended = await untilEnded(ws, op, signal, pauseMs);
  if (!ended) return undefined;
  const found = ended.state === "succeeded" ? readCheck(ended.progress) : undefined;
  if (!found) throw new ApiError(0, ended.error);
  return found;
}

/** The names go as typed: PostgreSQL takes a space at either end, and without it the name is another one. */
export const checkRequest = (a: SourceAnswers, unbounded: boolean): CheckRequest => ({
  publication_name: a.publicationName,
  tables: readTables(a.tables).tables,
  publication: a.publication,
  service: a.service,
  ...(unbounded ? { allow_unbounded_wal: true } : {}),
});

/** One check as the page knows it: what was asked, and the answer or the error. */
export interface Checked {
  request: CheckRequest;
  /** Undefined without an error: it has not ended in its time. */
  found?: SourceCheck | undefined;
  error?: unknown;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** Whether the check is about these answers. To take a source without a limit for its log is part of the check. */
export const isOf = (c: Checked, a: SourceAnswers): boolean =>
  same(c.request, checkRequest(a, c.request.allow_unbounded_wal === true));

/** What the server said of the fields that `request` still sends as `sent` did. */
export function refusedOf<R extends object>(error: unknown, sent: R | undefined, request: R): Problems {
  if (!sent) return {};
  const at = (of: R, key: string) => (of as Record<string, unknown>)[key];
  return Object.fromEntries(Object.entries(placed(error)).filter(([key]) => same(at(sent, key), at(request, key))));
}
/** The errors that stand on a field of these forms; an error without any is said for the form as a whole. */
export const placed = (error: unknown): Problems =>
  serverProblems(error, { role: "", publication_name: "", tables: "" });
