// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The one cache for what the server holds. Keys start with the root (`auth`, `me`, `org`, or `w` and the
// workspace), then the resource, its id and its parameters, so signing out or changing workspace drops a whole
// branch, and an event of a subject invalidates `[...root, subject.type]`. A workspace's keys sit under `w` so
// that a workspace named `me`, `org` or `auth` is not one of those roots.
import { MutationCache, QueryCache, QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "./api/client";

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
  return new QueryClient({
    queryCache: new QueryCache({ onError: on401 }),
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
}

/** Events that end more than their subject: the query branches they refresh besides their own. */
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

/** The queries a stream's event invalidates: those of its subject type under the stream's root, and of the others it
 * ends. The person's own stream names the caller (`person`), whose query is the root itself. */
export function refreshedBy(
  event: { type: string; subject?: { type: string } },
  keyRoot: readonly string[],
): { queryKey: readonly string[]; exact?: boolean }[] {
  if (!event.subject) return [];
  const own =
    event.subject.type === "person" && keyRoot.length === 1 && keyRoot[0] === "me"
      ? { queryKey: keyRoot, exact: true }
      : { queryKey: [...keyRoot, event.subject.type] };
  return [own, ...(ALSO_REFRESHES.get(event.type) ?? []).map((type) => ({ queryKey: [...keyRoot, type] }))];
}

export const keys = {
  authMethods: () => ["auth", "methods"] as const,
  setupLink: (code: string) => ["auth", "setup", code] as const,
  invitation: (code: string) => ["auth", "invitation", code] as const,
  version: () => ["version"] as const,
  me: () => ["me"] as const,
  recent: () => ["me", "recent"] as const,
  deviceRequest: (code: string) => ["me", "device-request", code] as const,
  // `token`: the subject type of `token.create|delete`.
  myTokens: () => ["me", "token", "list"] as const,
  // `credential` and `session`: the subject types of `credential.*`, `session.delete` and `session.revoke_all`.
  myCredentials: () => ["me", "credential", "list"] as const,
  mySessions: () => ["me", "session", "list"] as const,
  org: () => ["org"] as const,
  workspaces: () => ["org", "workspaces"] as const,
  // `person` is the subject type of `person.*`, so the organization's stream refreshes the list.
  /** Every person query: a change to one person touches the list and their page. */
  personAll: () => ["org", "person"] as const,
  people: () => ["org", "person", "list"] as const,
  person: (id: string) => ["org", "person", "one", id] as const,
  personOwned: (id: string) => ["org", "person", "one", id, "owned"] as const,
  // `team` and `team_member` are the subject types of `team.*` and `team_member.*`: a team's event refreshes the
  // list and its page, a member's event its members.
  /** Every team query: a rename or delete touches the list and the team's page. */
  teamAll: () => ["org", "team"] as const,
  teams: () => ["org", "team", "list"] as const,
  team: (id: string) => ["org", "team", "one", id] as const,
  /** Every member list, for a change that touches one. */
  teamMemberAll: () => ["org", "team_member"] as const,
  teamMembers: (id: string) => ["org", "team_member", id] as const,
  // `service_principal` and `token`: the subject types of `service_principal.*` and of a service token's `token.*`.
  /** Every service principal query: a rename or delete touches the list and the page. */
  servicePrincipalAll: () => ["org", "service_principal"] as const,
  servicePrincipals: () => ["org", "service_principal", "list"] as const,
  servicePrincipal: (id: string) => ["org", "service_principal", "one", id] as const,
  serviceTokens: (id: string) => ["org", "token", id] as const,
  // Agents: the list and each agent sit under the events' subject `agent`, the credentials of one
  // under `agent_credential`.
  agentAll: () => ["org", "agent"] as const,
  agents: () => ["org", "agent", "list"] as const,
  agent: (id: string) => ["org", "agent", "one", id] as const,
  agentCredentials: (id: string) => ["org", "agent_credential", id] as const,
  // `oidc_provider` and `setting`: the subject types of `oidc_provider.*` and `setting.update`.
  providers: () => ["org", "oidc_provider", "list"] as const,
  systemHealth: () => ["org", "system", "health"] as const,
  orgSettings: () => ["org", "setting", "list"] as const,
  workspace: (ws: string) => ["w", ws] as const,
  // The access page's keys: members, the roles bound to them, and grants by object.
  accessMembers: (ws: string) => ["w", ws, "workspace_member", "list"] as const,
  /** The picker's answer for Add members: what it finds follows no event. */
  principalSearch: (ws: string, q: string) => ["w", ws, "principal_search", q] as const,
  accessRoles: (ws: string) => ["w", ws, "role_binding", "list"] as const,
  /** Every grants answer of the workspace, for a change that touches one object or what it inherits. */
  grantAll: (ws: string) => ["w", ws, "grant"] as const,
  grants: (ws: string, object: string, grantee: string) => ["w", ws, "grant", object, grantee] as const,
  // `workspace_setting` and `workspace`: the subject types of `workspace_setting.set` and
  // `workspace.renamed`, for the settings page.
  settings: (ws: string) => ["w", ws, "workspace_setting", "list"] as const,
  workspaceOne: (ws: string) => ["w", ws, "workspace", "one"] as const,
  capabilities: (ws: string) => ["w", ws, "capabilities"] as const,
  search: (ws: string, q: string) => ["w", ws, "search", q] as const,
  onboarding: (ws: string) => ["w", ws, "onboarding"] as const,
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
  computeEvents: (ws: string, c: string) => ["w", ws, "compute", "one", c, "events"] as const,
  computeWorkload: (ws: string, c: string) => ["w", ws, "compute", "one", c, "workload"] as const,
  computeAdvice: (ws: string, c: string) => ["w", ws, "compute", "one", c, "advice"] as const,
  computeCapabilities: (ws: string, c: string) => ["w", ws, "compute", "one", c, "capabilities"] as const,
  health: (ws: string) => ["w", ws, "health"] as const,
  computeSizes: (ws: string) => ["w", ws, "compute-sizes"] as const,
  // `statement` is the subject type of `statement.state`: the event refreshes the statement's state.
  statement: (ws: string, id: string) => ["w", ws, "statement", id] as const,
  // The rows are under their own root so a state event never reads the pages again (a page read is not free).
  statementResult: (ws: string, id: string) => ["w", ws, "statement-result", id] as const,
  // The catalog tree and explorer: roots are the subject types of catalog's events, so `object.created`
  // in a schema refreshes that schema's level without touching the others.
  catalogs: (ws: string) => ["w", ws, "catalog", "list"] as const,
  schemas: (ws: string, cat: string) => ["w", ws, "schema", "list", cat] as const,
  objects: (ws: string, sch: string) => ["w", ws, "object", "list", sch] as const,
  object: (ws: string, id: string) => ["w", ws, "object", "one", id] as const,
  // A query record (B2): the Query page and the SQL editor's Plan tab read the same answer and keep the served
  // record itself here (each views it on its own), so either can fill the cache for the other.
  query: (ws: string, id: string, at?: { compute: string; session: string }) =>
    ["w", ws, "query", id, at?.compute ?? "", at?.session ?? ""] as const,
  /** Every query read of a workspace (the lists and the records), for a cancel or a run that changes them. */
  queryAll: (ws: string) => ["w", ws, "query"] as const,
  // The Queries page's two reads, by their filters; under `query`, so a `query.state` event refreshes them.
  queryList: (ws: string, which: "live" | "finished", filters: object) =>
    ["w", ws, "query", "list", which, filters] as const,
  // Jobs and runs: `run.state` is the event's subject type, and a run's end changes its
  // job's row (the strip, the last run), so the job list sits under `run` too.
  jobs: (ws: string) => ["w", ws, "run", "job", "list"] as const,
  // The coming fires of the jobs' schedules (`GET …/jobs/fires`), all or one job's; under the list's key, so whatever
  // refreshes the list after a job is created, saved, paused or resumed refreshes them too.
  jobFires: (ws: string, job?: string) => ["w", ws, "run", "job", "list", "fires", job ?? ""] as const,
  job: (ws: string, job: string) => ["w", ws, "run", "job", "one", job] as const,
  jobVersions: (ws: string, job: string) => ["w", ws, "run", "job", "versions", job] as const,
  // The next fires of a schedule being typed (`GET …/jobs/fires/preview`): no event changes them, time does.
  firePreview: (ws: string, expression: string, zone: string) =>
    ["w", ws, "fires", "preview", zone, expression] as const,
  // A job's runs (`GET …/runs?job=`), a page at a time.
  jobRuns: (ws: string, job: string) => ["w", ws, "run", "list", job] as const,
  // One run and its task attempts (`GET …/runs/{run}`, `…/tasks`).
  run: (ws: string, run: string) => ["w", ws, "run", "one", run] as const,
  // Two runs side by side (`GET …/runs/{a}/comparison?with={b}`): a change of either one changes it.
  runComparison: (ws: string, a: string, b: string) => ["w", ws, "run", "comparison", a, b] as const,
  runTasks: (ws: string, run: string) => ["w", ws, "run", "one", run, "tasks"] as const,
  // What projects deployed: the targets, then everything of one target (`person`: another person's row, for an admin).
  projects: (ws: string) => ["w", ws, "project", "list"] as const,
  projectTarget: (ws: string, project: string, target: string, person = "") =>
    ["w", ws, "project", "target", project, target, person] as const,
};
