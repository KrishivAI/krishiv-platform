// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a connection's test found. The ended operation carries its checks in `progress.checks`, which the API leaves
// untyped, and a server newer than the console may have more of them: what cannot be read is left out, and a name or a
// reason the console does not know is still shown in the server's words.
import type { Operation } from "./external.ts";

export type Check = {
  name: string;
  result: string;
  reason?: string;
  message?: string;
  fix?: string;
  sqlstate?: string;
};
/** What is known to be right although the test failed. */
export type Proved = "database" | "login" | "reach";
export type Verdict =
  /** It works. `notes` are the checks that failed without failing the test. */
  | { is: "works"; notes: Check[] }
  /** The database, or the way to it, said no. */
  | { is: "refused"; check: Check; proved?: Proved | undefined }
  /** The test did not get as far as an answer, which says nothing of the database. */
  | { is: "untested"; noWorker: boolean };

/** Tells whether changes can be followed. A connection that only reads works without it. */
const INFORMS = "cdc_setup";
const PROVES: readonly Proved[] = ["database", "login", "reach"];
const TEXTS = ["reason", "message", "fix", "sqlstate"] as const;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;

export function checksOf(op: Pick<Operation, "progress">): Check[] {
  const list = isObject(op.progress) ? op.progress.checks : undefined;
  if (!Array.isArray(list)) return [];
  return list.flatMap((c: unknown) => {
    if (!isObject(c) || typeof c.name !== "string" || typeof c.result !== "string") return [];
    const check: Check = { name: c.name, result: c.result };
    for (const key of TEXTS) {
      const value = c[key];
      if (typeof value === "string" && value !== "") check[key] = value;
    }
    return [check];
  });
}

/** What the test says; undefined stands for a test that had not ended when the waiting did. */
export function verdictOf(op: Pick<Operation, "state" | "progress" | "error"> | undefined): Verdict {
  const checks = op ? checksOf(op) : [];
  if (op?.state === "succeeded") return { is: "works", notes: checks.filter((c) => c.result === "failed") };
  const error = op?.error ?? undefined;
  if (error?.class !== "KRISHIV_CONNECTION_TEST_FAILED")
    return { is: "untested", noWorker: error?.class === "KRISHIV_CONNECTION_NO_WORKER" };
  const first = checks.find((c) => c.result === "failed" && c.name !== INFORMS);
  const check: Check = { ...(first ?? { name: "", result: "failed" }) };
  check.message ??= error.message;
  if (check.fix === undefined && error.hint) check.fix = error.hint;
  return {
    is: "refused",
    check,
    proved: PROVES.find((name) => checks.some((c) => c.name === name && c.result === "passed")),
  };
}

/** A sentence of the server in its parts: what stands between backticks is code. An odd backtick is only a character. */
export function codeParts(text: string): { code: boolean; text: string }[] {
  const parts = text.split("`");
  if (parts.length % 2 === 0) return [{ code: false, text }];
  return parts.map((part, i) => ({ code: i % 2 === 1, text: part })).filter((p) => p.text !== "");
}
