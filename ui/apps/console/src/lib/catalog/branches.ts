// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Zero-copy branches: the workspace's branches, or those that hold one table; create and discard. The shapes
// are the draft's (api/openapi.stub.json) until platformd serves them.
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";

export type Branch = components["schemas"]["Branch"];
type CreateBranch = components["schemas"]["CreateBranch"];

/** A branch's life in days: what the form offers first, and the server's limit. */
export const DEFAULT_LIFE_DAYS = 14;
export const MAX_LIFE_DAYS = 90;
/** A discard removes the branch's refs in the background: the list is read again this often until the row goes. */
const DISCARD_POLL_MS = 5000;

const RESERVED = ["main", "system", "admin", "users", "default", "krishiv", "workspace", "me"];

export type NameProblem = "invalid" | "reserved";

/** Why a name cannot be a branch's: the server's rules, so the form says it before the request. */
export function nameProblem(name: string): NameProblem | undefined {
  if (!/^[A-Za-z][A-Za-z0-9_-]{0,62}$/.test(name)) return "invalid";
  // The form of an id: the address takes either, so a name may not look like one.
  if (/^[a-z]+_[0-9a-hjkmnp-tv-z]{26}$/i.test(name)) return "invalid";
  return RESERVED.includes(name.toLowerCase()) ? "reserved" : undefined;
}

export const lifeOk = (days: number): boolean => Number.isInteger(days) && days >= 1 && days <= MAX_LIFE_DAYS;

/**
 * The create's body. The default life is left to the server. The longest is sent one minute short: the server counts
 * it from its own clock, which may be behind this one.
 */
export function createBody(name: string, days: number, table?: string, now: number = Date.now()): CreateBranch {
  const life = days * 86_400_000 - (days === MAX_LIFE_DAYS ? 60_000 : 0);
  return {
    name,
    ...(table === undefined ? { scope: "workspace" } : { scope: "table", table }),
    ...(days === DEFAULT_LIFE_DAYS ? {} : { expires_at: new Date(now + life).toISOString() }),
  };
}

export type BranchRefusal = "exists" | "too_many" | "reserved" | "forbidden" | "gone" | "other";

/** By the error's class: the code of these is `conflict` or `invalid_request`, as for any other refusal. */
const BY_CLASS: Record<string, BranchRefusal> = {
  KRISHIV_BRANCH_EXISTS: "exists",
  KRISHIV_TOO_MANY_BRANCHES: "too_many",
  KRISHIV_NAME_RESERVED: "reserved",
};

/** Why the server refused a create or a discard. */
export function branchRefusal(error: unknown): BranchRefusal {
  if (!(error instanceof ApiError)) return "other";
  if (error.status === 403) return "forbidden";
  if (error.status === 404) return "gone";
  return BY_CLASS[error.errorClass ?? ""] ?? "other";
}

/** Whether a live branch is past its end: it takes no more writes, and the server removes it at its next sweep. */
export const ended = (branch: Pick<Branch, "expires_at">, now: number = Date.now()): boolean =>
  Date.parse(branch.expires_at) <= now;

type BranchPage = { items: Branch[]; next_page_token?: string | null };

export const branchesQuery = (ws: string, table?: string) => ({
  queryKey: keys.branches(ws, table),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: BranchPage) => last.next_page_token ?? undefined,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/branches", {
        params: { path: { ws }, query: { table, page_size: "100", page_token: pageParam } },
      }),
    ),
  refetchInterval: (query: { state: { data?: { pages: BranchPage[] } } }) =>
    query.state.data?.pages.some((p) => p.items.some((b) => b.state === "discarding")) ? DISCARD_POLL_MS : false,
});

export const createBranch = async (ws: string, branch: CreateBranch) =>
  body(await api.POST("/api/v1/w/{ws}/branches", { params: { path: { ws } }, body: branch }));

export const discardBranch = async (ws: string, id: string) =>
  body(await api.DELETE("/api/v1/w/{ws}/branches/{branch}", { params: { path: { ws, branch: id } } }));
