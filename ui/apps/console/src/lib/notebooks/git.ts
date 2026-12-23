// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Git panel's calls and rules. A working copy lies under `git/{folder}/` of the person's own files volume; every
// operation on it is started with a POST, runs outside the page and is read until it ended. Both a refused start (an
// `ApiError`) and an operation that failed (its `error`) are turned into one `GitProblem`, worded in one place.
import { api, ApiError, body } from "#lib/api/client.ts";
import { dataPlane } from "#lib/api/data-plane.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/notebook.ts";

export type GitCopy = components["schemas"]["GitCopy"];
export type GitConflict = components["schemas"]["GitConflict"];
export type GitOperation = components["schemas"]["GitOperation"];
export type GitSide = components["schemas"]["GitSide"];

/** The person's own files, the only volume with working copies the console writes to; shared ones are read-only. */
const OWN_VOLUME = "me.files";
/** The page reads a running operation again after this long. */
export const POLL_MS = 1_000;
/** Reads of an operation that may fail in a row (the network is away) before the page gives up on it. */
const POLL_FAILURES = 10;
/** A conflict's side over this size is not shown. */
export const SIDE_MAX_BYTES = 1024 * 1024;

/** Where a file lies in a working copy: the copy's folder and the path in the repository. */
export function gitPlace(volume: string, path: string): { folder: string; inRepo: string } | undefined {
  if (volume !== OWN_VOLUME) return undefined;
  const [top, folder, ...rest] = path.split("/");
  if (top !== "git" || !folder || rest.length === 0 || rest.includes("")) return undefined;
  return { folder, inRepo: rest.join("/") };
}

/** The caller's copy in `folder`, as the last operation left it; undefined when the folder is no working copy. */
export async function findCopy(ws: string, folder: string): Promise<GitCopy | undefined> {
  const { copies } = body(await api.GET("/api/v1/w/{ws}/git-copies", { params: { path: { ws } } }));
  return copies.find((c) => c.folder === folder);
}

export async function readCopy(ws: string, c: string): Promise<GitCopy> {
  return body(await api.GET("/api/v1/w/{ws}/git-copies/{c}", { params: { path: { ws, c } } }));
}

export type GitAction =
  | { kind: "status" | "pull" | "push" | "abort_merge" }
  | { kind: "commit"; message: string; paths: string[] }
  | { kind: "checkout"; branch: string; create: boolean }
  | { kind: "discard"; paths: string[] };

/** Starts an operation on the copy; the answer is the operation, usually still queued. */
export async function startOperation(ws: string, c: string, a: GitAction): Promise<GitOperation> {
  const params = { path: { ws, c } };
  switch (a.kind) {
    case "status":
      return body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:status", { params }));
    case "pull":
      return body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:pull", { params }));
    case "push":
      return body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:push", { params }));
    case "abort_merge":
      return body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:abort-merge", { params }));
    case "commit":
      return body(
        await api.POST("/api/v1/w/{ws}/git-copies/{c}:commit", {
          params,
          body: { message: a.message, paths: a.paths },
        }),
      );
    case "checkout":
      return body(
        await api.POST("/api/v1/w/{ws}/git-copies/{c}:checkout", {
          params,
          body: a.create ? { branch: a.branch, create: true } : { branch: a.branch },
        }),
      );
    default:
      return body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:discard", { params, body: { paths: a.paths } }));
  }
}

export const running = (o: GitOperation) => o.state === "queued" || o.state === "running";

/**
 * Reads the operation every second until it ended. A read that fails for the network or a server error is tried
 * again, a refused one is thrown. Undefined when `alive` says nobody waits any more.
 */
export async function followOperation(
  ws: string,
  c: string,
  op: GitOperation,
  alive: () => boolean,
  wait: (ms: number) => Promise<void> = (ms) => new Promise((r) => setTimeout(r, ms)),
): Promise<GitOperation | undefined> {
  let failures = 0;
  while (running(op)) {
    await wait(POLL_MS);
    if (!alive()) return undefined;
    try {
      op = body(
        await api.GET("/api/v1/w/{ws}/git-copies/{c}/operations/{o}", { params: { path: { ws, c, o: op.id } } }),
      );
      failures = 0;
    } catch (e) {
      if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 429) throw e;
      if (++failures >= POLL_FAILURES) throw e;
    }
  }
  return op;
}

/** Settles one conflicted file with a whole side, or with the file as the person edited it. */
export async function resolveConflict(
  ws: string,
  c: string,
  path: string,
  take: "mine" | "theirs" | "edited",
): Promise<void> {
  body(await api.POST("/api/v1/w/{ws}/git-copies/{c}:resolve", { params: { path: { ws, c } }, body: { path, take } }));
}

/** What went wrong, from a refused start or from an operation that failed. `message` is untrusted text. */
export interface GitProblem {
  code: string;
  message: string;
  paths: string[];
  recovered: { path: string; recovered_path: string }[];
}

/** The page's own code: the operation was started, but reading it failed, so how it ended is not known. */
export const OUTCOME_UNKNOWN = "outcome-unknown";

const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);

export function problemOf(e: unknown): GitProblem {
  if (!(e instanceof ApiError)) return { code: "", message: "", paths: [], recovered: [] };
  // The generic `conflict` may stand in `code` with the name in `class`, as the catalog sends it.
  const code = e.errorClass.startsWith("KRISHIV_GIT_") ? e.errorClass : e.code;
  const details = e.body?.details as { paths?: unknown } | undefined;
  return { code, message: e.body?.message ?? "", paths: strings(details?.paths), recovered: [] };
}

/** The problem of an operation that ended; undefined when it is done. */
export function operationProblem(op: GitOperation): GitProblem | undefined {
  if (op.state === "done") return undefined;
  return {
    code: op.error?.code ?? "",
    message: op.error?.message ?? "",
    paths: op.error?.paths ?? [],
    recovered: op.error?.recovered ?? [],
  };
}

/** The problem in the page's words; `reason` is the remote's or Git's own text where it says more. */
export function problemText(p: GitProblem): { text: string; reason?: string } {
  switch (p.code) {
    case "KRISHIV_GIT_OPERATION_RUNNING":
      return { text: m.gitBusy() };
    case "KRISHIV_GIT_PUSH_REJECTED":
      return { text: m.gitPushRejected() };
    case "KRISHIV_GIT_REMOTE_REFUSED":
      return { text: m.gitRemoteRefused(), reason: p.message };
    case "KRISHIV_GIT_LOCAL_CHANGES":
      return { text: m.gitLocalChanges() };
    case "KRISHIV_GIT_CONFLICTS":
      return { text: p.paths.length > 0 ? m.gitSettleFirst({ count: p.paths.length }) : m.gitSettleAll() };
    case "KRISHIV_GIT_MERGING":
      return { text: m.gitMergingRefused() };
    case "KRISHIV_GIT_NOT_MERGING":
      return { text: m.gitNotMerging() };
    case "KRISHIV_GIT_AUTH_FAILED":
      return { text: m.gitAuthFailed() };
    case "KRISHIV_GIT_SECRET_NOT_ALLOWED":
      return { text: m.gitSecretNotAllowed() };
    case "KRISHIV_GIT_CREDENTIAL_HOST":
      return { text: m.gitCredentialHost() };
    case "KRISHIV_GIT_REMOTE_UNREACHABLE":
      return { text: m.gitUnreachable() };
    case "KRISHIV_GIT_TIMEOUT":
      return { text: m.gitTimeout() };
    case OUTCOME_UNKNOWN:
      return { text: m.gitOutcomeUnknown() };
    case "KRISHIV_GIT_OPERATION_LOST":
      return { text: p.recovered.length > 0 ? m.gitLostRecovered() : m.gitLost() };
    default:
      return { text: m.gitFailed(), reason: p.message || undefined };
  }
}

/** One side of a conflict as the panel shows it. */
export type SideView = { kind: "text"; text: string } | { kind: "absent" | "large" | "binary" };

/** A notebook as its cells' sources, one after the other; any other file as it is. */
export function sideText(text: string, path: string): string {
  if (!path.endsWith(".ipynb")) return text;
  try {
    const cells = (JSON.parse(text) as { cells?: unknown }).cells;
    if (!Array.isArray(cells)) return text;
    return cells.map((c: { source?: unknown }) => cellSource(c?.source)).join("\n\n");
  } catch {
    // Not JSON (conflict markers, a cut file): shown as it is.
    return text;
  }
}

const cellSource = (s: unknown): string => (Array.isArray(s) ? strings(s).join("") : typeof s === "string" ? s : "");

/** Reads both sides of a conflict through the relay, with a ticket for the copy. */
export async function readSides(
  ws: string,
  c: string,
  conflict: GitConflict,
): Promise<{ mine: SideView; theirs: SideView }> {
  const answer = body(
    await api.POST("/api/v1/w/{ws}/notebook-tickets", {
      params: { path: { ws } },
      body: { git_copy_id: c, right: "read" },
    }),
  );
  if (!("ticket" in answer)) throw new ApiError(409, undefined);
  const read = async (s: GitSide): Promise<SideView> => {
    if (s.absent || !s.relay_path) return { kind: "absent" };
    if ((s.size ?? 0) > SIDE_MAX_BYTES) return { kind: "large" };
    const res = await dataPlane(s.relay_path, answer.ticket, { method: "GET" }, { scheme: "Bearer" });
    // The size may not be said: the side read is held to the same limit.
    const blob = await res.blob();
    if (blob.size > SIDE_MAX_BYTES) return { kind: "large" };
    const text = await blob.text();
    return text.includes("\0") ? { kind: "binary" } : { kind: "text", text: sideText(text, conflict.path) };
  };
  const [mine, theirs] = await Promise.all([read(conflict.mine), read(conflict.theirs)]);
  return { mine, theirs };
}
