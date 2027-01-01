// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The one cache for what the server holds. Keys start with the root (`auth`, `me`, `org`, or `w` and the
// workspace), then the resource, its id and its parameters, so signing out or changing workspace drops a whole
// branch, and a change of a subject invalidates `[...root, subject]`. A workspace's keys sit under `w` so
// that a workspace named `me`, `org` or `auth` is not one of those roots.
import { hashKey, MutationCache, QueryCache, QueryClient } from "@tanstack/svelte-query";
import { onOtherPerson, personIs, readPersonBy, sessionEnded } from "./person";
import { api, ApiError, body } from "./api/client";

/**
 * A `403` that says the session is restricted: it may only enrol a second step, so the console shows the enrolment,
 * not a refusal. The frame answers code `permission_denied` with class `KRISHIV_SECOND_FACTOR_REQUIRED`, so the
 * class is read as well as the code.
 */
export function needsSecondFactor(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.status === 403 &&
    (SECOND_FACTOR.test(error.code) || SECOND_FACTOR.test(error.errorClass))
  );
}

const SECOND_FACTOR = /^(krishiv_)?second_factor_required$/i;

/**
 * `onUnauthenticated` runs on any `401`; `onSecondFactor` on a restricted session's `403
 * second_factor_required` (the enrolment page, then `next`).
 */
export function makeQueryClient(
  onUnauthenticated: () => void = () => {},
  onSecondFactor: () => void = () => {},
): QueryClient {
  const on401 = (error: unknown) => {
    if (error instanceof ApiError && error.status === 401) onUnauthenticated();
    else if (needsSecondFactor(error)) onSecondFactor();
  };
  const client = new QueryClient({
    queryCache: new QueryCache({
      onError: on401,
      // Before a page sees who it is: what another person typed here is dropped.
      onSuccess: (data, { queryHash }) => {
        if (queryHash === hashKey(frameKeys.me())) personIs(data as { id: string });
      },
    }),
    mutationCache: new MutationCache({ onError: on401 }),
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        // Every change is told. By default only a change of the fields read so far is, so a read that fails before the
        // page first looks at `isPending` or `error` (it waits for another read) would show as loading for good.
        notifyOnChangeProps: "all",
        // A 4xx will not change on a retry; anything else gets two more tries.
        retry: (failures, error) => !(error instanceof ApiError && error.status < 500) && failures < 2,
      },
    },
  });
  client.getQueryCache().subscribe((e) => {
    if (e.type === "removed" && e.query.queryHash === hashKey(frameKeys.me())) sessionEnded();
  });
  // Asked even when the cache holds no person any more, as after a sign-out: a refetch would find nothing to ask for.
  readPersonBy(() => {
    const me = client.defaultQueryOptions({ queryKey: frameKeys.me(), queryFn: readMe });
    return client.getQueryCache().build(client, me).fetch(me, { cancelRefetch: true });
  });
  // What was read for one person is not shown to the next: what a page shows now is read again. Of `me`, all but the
  // person, who was just read.
  onOtherPerson(
    () =>
      void client.resetQueries({
        predicate: ({ queryKey: [root, ...rest] }) =>
          root === "org" || root === "w" || (root === "me" && rest.length > 0),
      }),
  );
  return client;
}

/** Who is signed in. */
export const readMe = async () => body(await api.GET("/api/v1/me"));

/**
 * Holds `me` as the server answered it to something else than the read of it. The cache notes the person only for what
 * it read itself, so it is noted here: work begun now would otherwise take the next one found for the same.
 */
export function knowMe(client: QueryClient, me: Awaited<ReturnType<typeof readMe>>): void {
  personIs(me);
  client.setQueryData(frameKeys.me(), me);
}

/** Changes that end more than their subject: the query branches they refresh besides their own. */
const ALSO_REFRESHES: ReadonlyMap<string, readonly string[]> = new Map([
  ["credential.update", ["session", "token"]],
  ["session.revoke_all", ["token"]],
  // Access: a membership or a role changes both lists, what anyone holds here, and one's own capabilities.
  ["role_binding.set", ["grant", "capabilities"]],
  ["workspace.member_add", ["role_binding", "grant", "capabilities"]],
  ["workspace.member_remove", ["role_binding", "grant", "capabilities"]],
  // People and teams: a team's members change its member count and the person's teams column; a team's name shows
  // in that column; a person's name and state show in the member lists.
  ["team.member_add", ["team", "person"]],
  ["team.member_remove", ["team", "person"]],
  ["team.update", ["person", "agent"]],
  ["team.delete", ["person"]],
  ["person.update", ["team_member", "agent"]],
  ["person.deactivate", ["team_member"]],
  ["person.reactivate", ["team_member"]],
  ["person.accept", ["team_member"]],
  // Agents: a new owner and a delete end the credentials.
  ["agent.transfer", ["agent_credential"]],
  ["agent.delete", ["agent_credential"]],
]);

/** The changes whose subject is not what their name starts with. */
const SUBJECT: ReadonlyMap<string, string> = new Map([
  ["me.update", "person"],
  ["workspace.member_add", "workspace_member"],
  ["workspace.member_remove", "workspace_member"],
  ["team.member_add", "team_member"],
  ["team.member_remove", "team_member"],
]);

/** The queries a change (`team.update`) touches: those of its subject under `keyRoot`, and of the others it ends.
 * Under the person's own root, `person` is the caller, whose query is the root itself. */
export function refreshedBy(
  change: string,
  keyRoot: readonly string[],
): { queryKey: readonly string[]; exact?: boolean }[] {
  const subject = SUBJECT.get(change) ?? change.split(".", 1)[0]!;
  const own =
    subject === "person" && keyRoot.length === 1 && keyRoot[0] === "me"
      ? { queryKey: keyRoot, exact: true }
      : { queryKey: [...keyRoot, subject] };
  return [own, ...(ALSO_REFRESHES.get(change) ?? []).map((type) => ({ queryKey: [...keyRoot, type] }))];
}

/** The keys the frame itself reads, which every page loads; a page's own go in `query.ts`. */
export const frameKeys = {
  version: () => ["version"] as const,
  me: () => ["me"] as const,
  org: () => ["org"] as const,
  workspaces: () => ["org", "workspaces"] as const,
  workspace: (ws: string) => ["w", ws] as const,
  capabilities: (ws: string) => ["w", ws, "capabilities"] as const,
  /** The feature flags' values in a workspace. */
  workspaceFlags: (ws: string) => ["w", ws, "flags"] as const,
  /** The workspace's id for its plain links: a rename (`workspace.renamed`) reads it again. */
  workspaceId: (ws: string) => ["w", ws, "workspace", "id"] as const,
  operation: (ws: string, op: string) => ["w", ws, "operation", op] as const,
  // `compute` is the subject type of `compute.state`, so one event refreshes the list and the page.
  /** Every compute query of a workspace, for a change that touches the list and the pages. */
  computeAll: (ws: string) => ["w", ws, "compute"] as const,
  computes: (ws: string) => ["w", ws, "compute", "list"] as const,
  usableComputes: (ws: string) => ["w", ws, "compute", "usable"] as const,
  compute: (ws: string, c: string) => ["w", ws, "compute", "one", c] as const,
  computeSessions: (ws: string, c: string) => ["w", ws, "compute", "one", c, "sessions"] as const,
  computeReports: (ws: string, c: string) => ["w", ws, "compute", "one", c, "report-tokens"] as const,
  computeEvents: (ws: string, c: string) => ["w", ws, "compute", "one", c, "events"] as const,
  computeWorkload: (ws: string, c: string) => ["w", ws, "compute", "one", c, "workload"] as const,
  computeCapabilities: (ws: string, c: string) => ["w", ws, "compute", "one", c, "capabilities"] as const,
  computeSizes: (ws: string) => ["w", ws, "compute-sizes"] as const,
  // `workspace_setting` is the subject type of `workspace_setting.set`; the settings page refreshes it on a save.
  /** The workspace's `compute.default`, which the compute pickers start from. */
  defaultCompute: (ws: string) => ["w", ws, "workspace_setting", "compute.default"] as const,
  /** Whether the sample data is there: under `object`, so a change of the catalog asks again. */
  sampleLoaded: (ws: string) => ["w", ws, "object", "sample"] as const,
};
