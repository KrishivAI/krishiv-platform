// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The query keys the pages use: the frame's and their own (how a key is built: `frame-query.ts`). What every page
// loads imports `frame-query.ts` instead, so a new key here adds nothing to the frame's size;
// the catalog pages' keys are in `catalog/keys.ts`.
import { frameKeys } from "./frame-query";

export const keys = {
  ...frameKeys,
  authMethods: () => ["auth", "methods"] as const,
  setupLink: (code: string) => ["auth", "setup", code] as const,
  invitation: (code: string) => ["auth", "invitation", code] as const,
  deviceRequest: (code: string) => ["me", "device-request", code] as const,
  // `token`: the subject type of `token.create|delete`.
  myTokens: () => ["me", "token", "list"] as const,
  // `credential` and `session`: the subject types of `credential.*`, `session.delete` and `session.revoke_all`.
  myCredentials: () => ["me", "credential", "list"] as const,
  mySessions: () => ["me", "session", "list"] as const,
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
  // `oidc_provider` and `setting`: the subject types of `oidc_provider.*` and `setting.update`.
  providers: () => ["org", "oidc_provider", "list"] as const,
  orgSettings: () => ["org", "setting", "list"] as const,
  // The access page's keys: members, the roles bound to them, and grants by object.
  accessMembers: (ws: string) => ["w", ws, "workspace_member", "list"] as const,
  /** The picker's answer for Add members: what it finds follows no event. */
  principalSearch: (ws: string, q: string) => ["w", ws, "principal_search", q] as const,
  accessRoles: (ws: string) => ["w", ws, "role_binding", "list"] as const,
  /** Every grants answer of the workspace, for a change that touches one object or what it inherits. */
  grantAll: (ws: string) => ["w", ws, "grant"] as const,
  grants: (ws: string, object: string, grantee: string) => ["w", ws, "grant", object, grantee] as const,
  /** Whether the caller holds MANAGE on an object (its own `access:explain`): under `grant`, so a change reads it again. */
  manages: (ws: string, object: string) => ["w", ws, "grant", object, "~manage"] as const,
  // `workspace_setting` and `workspace`: the subject types of `workspace_setting.set` and
  // `workspace.renamed`, for the settings page.
  settings: (ws: string) => ["w", ws, "workspace_setting", "list"] as const,
  workspaceOne: (ws: string) => ["w", ws, "workspace", "one"] as const,
  // `statement` is the subject type of `statement.state`: the event refreshes the statement's state.
  statement: (ws: string, id: string) => ["w", ws, "statement", id] as const,
  // The rows are under their own root so a state event never reads the pages again (a page read is not free).
  statementResult: (ws: string, id: string) => ["w", ws, "statement-result", id] as const,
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
};
