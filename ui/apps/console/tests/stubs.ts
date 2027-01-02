// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The API a signed-in page reads, stubbed for Playwright (api/openapi.stub.json shapes): me, the workspaces, the
// capability report and the version. A route that no row serves yet has no answer here, as on the server, so a page
// that calls one fails its tests (src/lib/api/served.test.ts holds the list); the setup read has one, all steps done, so Home stays Home. `settled` waits for the frame's reads
// and `idle` for the API to go quiet.
import { expect, type Page, type Request, type Route } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { WORKSPACE_MAINTENANCE, WORKSPACE_MAINTENANCE_PATH } from "./maintenance-stubs";
import { agentAnswer, isAgentDelete, isAgentMade } from "./stubs-agents";
import { auditAnswer } from "./stubs-audit";
import { connectorAnswer } from "./stubs-connectors";
import { flagAnswer, isFlagDelete } from "./stubs-flags";
import { pipelineAnswer } from "./stubs-pipelines";
import { projectAnswer } from "./stubs-projects";
import { proposalAnswer, type Decisions } from "./stubs-proposals";

export const ME = {
  id: "m-1",
  name: "Asha Rao",
  email: "asha@example.com",
  theme: "system",
  organization_admin: true,
  max_token_lifetime_days: 365,
  version: 1,
};

export const ORGANIZATION = {
  id: "org_01jde6x3rgf8xsrbaebxn7q33a",
  name: "Acme Data",
  region: "eu-central",
  created_at: "2026-11-02T09:00:00Z",
  version: 1,
};
/** The organization's overview (`/org`): one line of attention per kind that has a link. */
export const OVERVIEW = {
  organization: {
    name: ORGANIZATION.name,
    edition: "open",
    version: "0.2.0",
    created_at: ORGANIZATION.created_at,
  },
  people: {
    active: 41,
    invited: 3,
    invitations_expiring: 1,
    invitations_expired: 1,
    deactivated: 6,
    needs_reset: 2,
    teams: 5,
    service_principals: 4,
    active_tokens: 17,
  },
  sign_in: {
    methods: "password_and_second_step",
    oidc_providers_total: 2,
    oidc_providers: [
      { name: "Acme Entra ID", enabled: true },
      { name: "Old Okta", enabled: false },
    ],
  },
  workspaces: {
    total: 2,
    items: [
      { id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", state: "active" },
      { id: "ws_01jde6x3rgf8xsrbaebxn7q37b", name: "acme-staging", state: "creating" },
    ],
  },
  administrators: {
    total: 1,
    items: [{ kind: "person", id: "usr_01jde6x3rgf8xsrbaebxn7q35c", name: "Asha Rao" }],
  },
  system: { state: "attention" },
  attention: [
    { kind: "system" },
    { kind: "single_administrator" },
    { kind: "needs_reset", count: 2 },
    { kind: "invitations_expired", count: 1 },
    { kind: "invitations_expiring", count: 1 },
  ],
};
/** The organization's quotas: 64 vCPUs running at once. */
export const QUOTAS = { compute_vcpus: 64, version: 2 };
export const WORKSPACE = {
  id: "ws_01jde6x3rgf8xsrbaebxn7q37a",
  name: "acme",
  endpoint_label: "acme-7f3k",
  state: "active",
  version: 3,
  created_at: "2026-11-01T09:00:00Z",
};

export const WORKSPACES = {
  items: [
    WORKSPACE,
    {
      id: "ws_01jde6x3rgf8xsrbaebxn7q37c",
      name: "beta",
      endpoint_label: "beta-2m9q",
      state: "active",
      version: 1,
      created_at: "2026-11-20T09:00:00Z",
    },
  ],
};

/** Every workspace of the organization, the one Asha is only a member of too. */
export const ALL_WORKSPACES: Overrides = {
  "GET /api/v1/org/workspaces": {
    json: {
      items: [...WORKSPACES.items, { ...WORKSPACE, id: "ws_01jde6x3rgf8xsrbaebxn7q37b", name: "samples" }],
    },
  },
};

/** The settings for agents and MCP of the workspace acme. */
export const AGENT_SETTINGS = {
  mcp_enabled: true,
  mcp_data_tools: "metadata_only",
  approval_expiry_seconds: 86_400,
  default_mcp_compute: null as string | null,
  defaults: { max_result_rows: 500 },
  person_tool_calls_per_minute: 30,
  version: 2,
};

/** Each workspace setting the settings page edits: the defaults of tenancy section 5, two of them set. */
export const SETTINGS: Record<string, { key: string; value: unknown; version: number; set_at: string }> =
  Object.fromEntries(
    [
      { key: "compute.default", value: "cmp-2", version: 2 },
      { key: "schema.personal_quota_bytes", value: 100_000_000_000, version: 0 },
      { key: "results.sharing_enabled", value: true, version: 0 },
    ].map((s) => [s.key, { ...s, set_at: WORKSPACE.created_at }]),
  );

/** Each organization setting the console edits: the sign-in page's (the defaults of identity section 6a, one of them
 * set) and the product analytics of the settings page. */
export const ORG_SETTINGS: Record<string, { key: string; value: unknown; version: number; set_at: string }> =
  Object.fromEntries(
    [
      { key: "sign_in.methods", value: "password_and_second_step", version: 0 },
      { key: "sign_in.second_steps", value: ["passkey", "totp", "recovery"], version: 0 },
      { key: "session.idle_minutes", value: 720, version: 0 },
      { key: "token.max_days", value: 90, version: 3 },
      { key: "analytics.events", value: "off", version: 0 },
      { key: "analytics.retention_days", value: 90, version: 2 },
    ].map((s) => [s.key, { ...s, set_at: WORKSPACE.created_at }]),
  );

/** The organization's identity providers (`OidcProvider`): one on, one off. */
export const PROVIDERS = {
  items: [
    {
      id: "idp_01jde6x3rgf8xsrbaebxn7q36a",
      name: "Okta",
      issuer: "https://acme.okta.com",
      client_id: "0oa1b2c3",
      client_secret_ref: "org/okta-client-secret",
      owns_email_domains: true,
      enabled: true,
      version: 4,
    },
    {
      id: "idp_01jde6x3rgf8xsrbaebxn7q36b",
      name: "Google",
      issuer: "https://accounts.google.com",
      client_id: "acme.apps.example",
      client_secret_ref: "org/google-client-secret",
      owns_email_domains: false,
      enabled: false,
      version: 1,
    },
  ],
};

export const CAPABILITIES = {
  verbs: { notebook: ["CREATE"], table: ["CREATE"] },
  pages: ["home", "catalog", "sql", "files", "jobs", "pipelines", "computes", "queries", "access", "settings"],
  closed: [],
};

/** An admin whose menu has Audit, with the id the member list gives Asha Rao. */
export const AUDIT_OVERRIDES = {
  "GET /api/v1/me": { json: { ...ME, id: "usr_01jde6x3rgf8xsrbaebxn7q35a" } },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "audit"] },
  },
};

/** The Monitoring page's answer (`GET …/health`): one compute failed beside running ones, queries in order. */
export const HEALTH = {
  state: "attention",
  checked_at: "2026-11-28T17:40:56Z",
  parts: [
    {
      part: "computes",
      state: "attention",
      reason: "compute_failed",
      counts: { failed: 1, running: 2, stopped: 1 },
    },
    {
      part: "queries",
      state: "ok",
      window: "PT24H",
      counts: { cancelled: 6, failed: 31, finished: 1842, not_own: 4, undiagnosed: 0 },
      queue_wait_p95_ms: 840,
      top_failures: [
        { error_class: "TABLE_OR_VIEW_NOT_FOUND", count: 14 },
        { error_class: "UNRESOLVED_COLUMN.WITH_SUGGESTION", count: 9 },
        { error_class: "KRISHIV_RESOURCE_EXHAUSTED", count: 4 },
      ],
    },
  ],
};

/** `GET …/failure-causes`: the week still running with failures not diagnosed yet, two whole ones and a partly kept one. */
export const FAILURE_CAUSES = {
  checked_at: "2026-11-28T17:40:56Z",
  kept_days: 21,
  weeks: [
    {
      starts_at: "2026-11-23T00:00:00Z",
      ends_at: "2026-11-30T00:00:00Z",
      current: true,
      partly_kept: false,
      failures: 131,
      explained: 118,
      unexplained: 11,
      undiagnosed: 2,
      causes: [
        { cause: "not_found", count: 61 },
        { cause: "query_error", count: 38 },
        { cause: "out_of_memory", count: 12 },
        { cause: "time_limit", count: 5 },
        { cause: "storage", count: 2 },
      ],
    },
    {
      starts_at: "2026-11-16T00:00:00Z",
      ends_at: "2026-11-23T00:00:00Z",
      current: false,
      partly_kept: false,
      failures: 1204,
      explained: 1087,
      unexplained: 117,
      undiagnosed: 0,
      causes: [
        { cause: "query_error", count: 702 },
        { cause: "not_found", count: 385 },
      ],
    },
    {
      starts_at: "2026-11-09T00:00:00Z",
      ends_at: "2026-11-16T00:00:00Z",
      current: false,
      partly_kept: false,
      failures: 0,
      explained: 0,
      unexplained: 0,
      undiagnosed: 0,
      causes: [],
    },
    {
      starts_at: "2026-11-02T00:00:00Z",
      ends_at: "2026-11-09T00:00:00Z",
      current: false,
      partly_kept: true,
      failures: 9,
      explained: 9,
      unexplained: 0,
      undiagnosed: 0,
      causes: [{ cause: "compute_lost", count: 9 }],
    },
  ],
  unexplained_classes: [
    { error_class: "KRISHIV_SHUFFLE_FETCH_FAILED", count: 96 },
    { error_class: "UNSUPPORTED_FEATURE.LATERAL_COLUMN_ALIAS_IN_AGGREGATE_FUNC", count: 32 },
  ],
};

/** `GET /api/v1/org/system/health`: one part that needs attention, one that has failed, one that was not read. */
export const SYSTEM_HEALTH = {
  state: "failing",
  checked_at: "2026-11-28T17:40:56Z",
  version: { platform: "0.2.0", release: "0.2", schema_release: "0.2", oldest_release: "0.1" },
  parts: [
    { part: "database", state: "ok", counts: { answer_ms: 3, app_pool_idle: 4, app_pool_max: 20, app_pool_size: 6 } },
    {
      part: "storage",
      state: "failing",
      reason: "not_writable",
      fix: "the folder `KRISHIV_STORAGE_ROOT` names must be a folder `platformd` can write, on the disk the install chose; see the install guide's storage section",
    },
    {
      part: "signing_key",
      state: "attention",
      reason: "renewal_due",
      counts: { seconds_left: 1_036_800 },
      fix: "see `platformd`'s log for `install_authority_*`",
    },
    {
      part: "collector",
      state: "unavailable",
      reason: "not_running",
      fix: "nothing to do: this release's `platformd` starts no records collector",
    },
    { part: "disk", state: "ok", counts: { free_bytes: 214_748_364_800, free_percent: 43 } },
  ],
};

/** The backup schedule: daily, kept in the install's own object store, which is on the same machine. */
export const BACKUP_SCHEDULE = {
  enabled: true,
  cron: "0 2 * * *",
  timezone: "UTC",
  keep: 7,
  target: "install",
  targets: [
    { name: "install", same_machine: true },
    { name: "offsite", same_machine: false },
  ],
  next_at: "2026-11-29T02:00:00Z",
  version: 3,
};

const backup = (id: string, day: string, more: object) => ({
  id: `bkp_01jde6x3rgf8xsrbaebxn7${id}`,
  state: "complete",
  trigger: "schedule",
  target: "install",
  platform_version: "0.3.0",
  requested_at: `${day}T02:00:00Z`,
  started_at: `${day}T02:00:04Z`,
  finished_at: `${day}T02:01:16Z`,
  size_bytes: 48_234_496,
  ...more,
});
export const BACKUP_ASKED = {
  id: "bkp_01jde6x3rgf8xsrbaebxn7q9zz",
  state: "queued",
  trigger: "manual",
  target: "install",
  requested_at: "2026-11-28T17:41:00Z",
};
/** The backups, newest first: one that failed, one made by the schedule, and one before an upgrade that was tried. */
export const BACKUPS = [
  backup("q9c3", "2026-11-28", { state: "failed", reason: "target_unreachable", size_bytes: null }),
  backup("q9c2", "2026-11-27", {}),
  backup("q9c1", "2026-11-26", { trigger: "upgrade", target: "offsite", verified_at: "2026-11-26T09:30:00Z" }),
];

/** A person who may decide on requests: the Access page has them as its last tab. */
export const APPROVALS_OVERRIDES = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "approvals"] },
  },
};

/** Activity has its Health tab in the menu of a person whose capability report names it; this one may see everyone's queries. */
export const MONITORING_OVERRIDES = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "monitoring"], monitor: ["etl-m"] },
  },
};

export const VERSION = { platform: "0.1.0", api: "1" };

/** `GET /api/v1/auth/methods` (`SignInMethods`): no person's name or host on a public route. */
export const AUTH_METHODS = {
  password: true,
  passkey: false,
  authenticator_app: true,
  oidc: [{ id: "okta", name: "Okta" }],
  device: true,
};

/** The setup link `krishiv admin init` printed: 41 minutes left when the page reads it. */
export const setupLink = () => ({
  kind: "setup",
  host: "krishiv.internal.example.com",
  version: "0.1.0",
  expires_at: new Date(Date.now() + 40.5 * 60_000).toISOString(),
});

/** `GET /api/v1/auth/invitations/{code}` (`Invitation`): the methods the invitee may accept with. */
export const INVITATION = {
  organization: "Acme",
  inviter: "Dana Ito",
  email: "m***@example.com",
  expires_at: "2026-12-01T12:00:00Z",
  methods: AUTH_METHODS,
};

/** A CLI's request, ten minutes to run. */
export const deviceRequest = () => ({
  host: "priya-mbp",
  address: "203.0.113.24",
  place: "Pune, India",
  requested_at: "2026-11-28T18:21:00Z",
  expires_at: new Date(Date.now() + 10 * 60_000).toISOString(),
});

/** What an MCP client asks for on the consent page. */
export const CLIENT_CONSENT = {
  client_name: "Desk assistant",
  redirect_uri: "http://127.0.0.1:43117/callback",
  workspace_id: "ws_01jde6x3rgf8xsrbaebxn7q37a",
  workspace_name: "Acme analytics",
};

/** `GET …/usage/forecast`, as an admin reads it. */
export const FORECAST = {
  month: "2026-11",
  spent: 770_000,
  expected: 825_000 as number | null,
  pace_days: 7 as number | null,
  reason: null as string | null,
  cost_missing_sizes: [] as string[],
};

/** `GET …/usage/size-advice`: no compute's size looks wrong. */
export const SIZE_ADVICE = {
  from: "2026-11-14",
  to: "2026-11-27",
  items: [] as Record<string, unknown>[],
};

/** `GET …/usage` by person, as an admin reads it. */
export const USAGE = {
  workspace_id: "ws_01jde6x3rgf8xsrbaebxn7q37a",
  from: "2026-10-29T17:41:00Z",
  to: "2026-11-28T17:41:00Z",
  group_by: ["person"],
  basis: "hours",
  scope: "workspace",
  is_final: false,
  idle_basis: "own",
  job_attribution: { task_kinds: [] as string[] },
  other_keys: [] as string[],
  not_metered_computes: [] as { id: string; name: string }[],
  reported_by_computes: [] as { id: string; name: string; queries: number; cpu_ns: number }[],
  cores_missing_sizes: [] as string[],
  cost_missing_sizes: [] as string[],
  totals: {
    queries: 18_240,
    wall_ns: 1.0728e15,
    cpu_ns: 3.2184e15,
    bytes_scanned: 3_408_486_046_105,
    compute_hours: 412.5,
    core_hours: 6_600,
    cost: 825_000,
  },
  groups: [
    {
      kind: "value",
      person: "sp_nightly",
      person_name: "nightly-stats",
      person_kind: "service",
      queries: 2_880,
      wall_ns: 7.7148e14,
      cpu_ns: 2.31e15,
      bytes_scanned: 2_089_072_092_774,
      compute_hours: 214.25,
      core_hours: 3428,
      cost: 428500,
    },
    {
      kind: "value",
      person: "usr_asha",
      person_name: "Asha Rao",
      person_kind: "person",
      queries: 15_000,
      wall_ns: 3.0132e14,
      cpu_ns: 9.08e14,
      bytes_scanned: 1_319_413_953_331,
      compute_hours: 83.7,
      core_hours: 1339.2,
      cost: 167400,
    },
    {
      kind: "value",
      person: "usr_meera",
      person_name: "Meera Kapoor",
      person_kind: "person",
      queries: 360,
      wall_ns: 4.2e10,
      cpu_ns: 4.0e11,
      bytes_scanned: 734_003_200,
      compute_hours: 0.05,
      core_hours: 0.8,
      cost: 100,
    },
    {
      kind: "idle",
      queries: 0,
      wall_ns: 0,
      cpu_ns: 0,
      bytes_scanned: 0,
      compute_hours: 114.5,
      core_hours: 1832,
      cost: 229000,
    },
  ],
  truncated: false,
};

/** The same period by day: day 12 had no query, and day 20 ran on a size without a rate, so its cost is not known. */
export const USAGE_DAYS = {
  ...USAGE,
  group_by: ["day"],
  groups: Array.from({ length: 31 }, (_, i) => ({
    kind: "value",
    day: new Date(Date.UTC(2026, 9, 29 + i)).toISOString(),
    queries: 400 + ((i * 7) % 11) * 40,
    wall_ns: (20 + ((i * 7) % 11)) * 1e12,
    cpu_ns: (60 + ((i * 7) % 11)) * 1e12,
    bytes_scanned: (80 + ((i * 7) % 11)) * 1024 ** 3,
    compute_hours: 10 + ((i * 7) % 11),
    core_hours: 160 + ((i * 7) % 11) * 16,
    cost: i === 20 ? undefined : 20_000 + ((i * 7) % 11) * 2_000,
  })).filter((_, i) => i !== 12),
};

/** The computes pages' clock: the stubs' times are written against it (`page.clock.setFixedTime(NOW)`). */
export const NOW = "2026-11-28T17:41:00Z";

const GIB = 1024 ** 3;
export const SIZES = {
  items: [
    { name: "XS", cpu: 4, memory_bytes: 16 * GIB, local_disk_bytes: 100 * GIB, machines: 1, available: true },
    { name: "S", cpu: 8, memory_bytes: 32 * GIB, local_disk_bytes: 200 * GIB, machines: 1, available: true },
    { name: "M", cpu: 16, memory_bytes: 64 * GIB, local_disk_bytes: 400 * GIB, machines: 1, available: true },
  ],
};

const endpoints = (label: string) => ({
  spark_connect: `${label}.w7k2q.local.krishiv.example.com`,
  flight_sql: `${label}-f.w7k2q.local.krishiv.example.com`,
  port: 443,
  tls_root: "public",
});
const ASHA = { id: "p-1", kind: "person", name: "Asha Rao" };
const ALL = ["USE", "RUN", "MANAGE"];

/** Three computes of the wireframe (computes.html): etl-m and default running, bi stopped; the caller has MANAGE. */
export const COMPUTES = {
  items: [
    {
      id: "cmp-1",
      name: "etl-m",
      kind: "shared",
      state: "running",
      start_refusal: null,
      size: "M",
      backend: "local",
      engine_setting: "stable",
      engine_version: "0.4.0",
      idle_timeout: 900,
      limits: {
        concurrency: 8,
        memory_per_query_bytes: null,
        time_limit_seconds: null,
        scan_bytes: null,
        result_bytes: null,
      },
      running_queries: 1,
      queued_queries: 1,
      running_since: "2026-11-28T14:02:00Z",
      idle_stop_at: null,
      endpoints: endpoints("c3xq7"),
      privileges: ALL,
      generation: 7,
      wake: "on_connect",
      spark_version: "4.2.0",
      profile: null,
      workload: null,
      owner_principal: ASHA,
      created_at: "2026-11-27T09:30:00Z",
    },
    {
      id: "cmp-2",
      name: "default",
      kind: "shared",
      state: "running",
      start_refusal: null,
      size: "XS",
      backend: "docker",
      engine_setting: "stable",
      engine_version: "0.4.0",
      idle_timeout: 1800,
      limits: {
        concurrency: null,
        memory_per_query_bytes: null,
        time_limit_seconds: null,
        scan_bytes: null,
        result_bytes: null,
      },
      running_queries: 0,
      queued_queries: 0,
      running_since: "2026-11-28T17:11:00Z",
      idle_stop_at: "2026-11-28T18:03:00Z",
      endpoints: endpoints("d9m2a"),
      privileges: ALL,
      generation: 2,
      wake: "on_connect",
      spark_version: "4.2.0",
      profile: null,
      workload: null,
      owner_principal: ASHA,
      created_at: "2026-11-27T09:30:00Z",
    },
    {
      id: "cmp-3",
      name: "bi",
      kind: "shared",
      state: "stopped",
      start_refusal: "stopped_by_user",
      size: "S",
      backend: "local",
      engine_setting: "0.4",
      engine_version: null,
      idle_timeout: 1800,
      limits: {
        concurrency: null,
        memory_per_query_bytes: null,
        time_limit_seconds: null,
        scan_bytes: null,
        result_bytes: null,
      },
      running_queries: null,
      queued_queries: null,
      running_since: null,
      idle_stop_at: null,
      endpoints: null, // no member takes sessions
      privileges: ALL,
      generation: 4,
      wake: "on_connect",
      spark_version: "4.2.0",
      profile: null,
      workload: null,
      owner_principal: ASHA,
      created_at: "2026-11-27T09:30:00Z",
    },
  ],
};

const group = (group_id: string, parent_id: string, more: Record<string, unknown>) => ({
  group_id,
  parent_id,
  state: "active",
  scheduling_policy: "weighted_fair",
  scheduling_weight: 1,
  priority: 0,
  workload_class: "batch",
  hard_concurrency_limit: 8,
  max_queued: 20,
  soft_memory_limit_bytes: null,
  per_query_memory_limit_bytes: null,
  scan_quota_bytes: null,
  scan_quota_period_s: null,
  running: 0,
  queued: 0,
  memory_reserved_bytes: 0,
  scan_bytes_in_window: null,
  scan_window_resets_at: null,
  ...more,
});

/** etl-m's resource groups (admin.v1 ListResourceGroups): root, etl at its running limit with one waiting, and
 * adhoc with a scan quota; root's counters hidden (no Monitor on an ancestor). */
export const WORKLOAD = {
  items: [
    group("root", "", { running: null, queued: null, memory_reserved_bytes: null, soft_memory_limit_bytes: 48 * GIB }),
    group("root.etl", "root", {
      workload_class: "etl",
      scheduling_weight: 3,
      hard_concurrency_limit: 1,
      running: 1,
      queued: 1,
      memory_reserved_bytes: 6 * GIB,
      soft_memory_limit_bytes: 32 * GIB,
      per_query_memory_limit_bytes: 16 * GIB,
    }),
    group("root.adhoc", "root", {
      workload_class: "interactive",
      scheduling_policy: "query_priority",
      priority: 5,
      max_queued: 0,
      scan_quota_bytes: 100 * GIB,
      scan_quota_period_s: 3600,
      scan_bytes_in_window: 12 * GIB,
      scan_window_resets_at: "2026-11-28T18:00:00Z",
    }),
  ],
};

export const SESSIONS = {
  items: [
    {
      id: "s-1",
      opened_at: "2026-11-28T14:05:00Z",
      principal: { id: "sp-9", kind: "service_principal", name: "nightly-stats", agent: false },
      job_run_id: "run-41",
      client: "job",
      client_detail: null,
      catalog: "main.ops",
      running: true,
      idle_since: null,
      closable: true,
    },
    {
      id: "s-2",
      opened_at: "2026-11-28T16:50:00Z",
      principal: { id: "p-2", kind: "person", name: "Arjun Rao", agent: false },
      job_run_id: null,
      client: "pyspark",
      client_detail: "PySpark 4.0",
      catalog: "main",
      running: false,
      idle_since: "2026-11-28T17:37:00Z",
      closable: true,
    },
    {
      id: "s-3",
      opened_at: "2026-11-28T17:02:00Z",
      principal: { id: "sp-3", kind: "service_principal", name: "fleet-bot", agent: true },
      job_run_id: null,
      client: "mcp",
      client_detail: "MCP",
      catalog: "samples",
      running: false,
      idle_since: "2026-11-28T17:29:00Z",
      closable: true,
    },
  ],
  next_page_token: null,
};

/** What the server writes: its own steps in its own words, with no person's name. */
export const EVENTS = {
  items: [
    ["MemberRunning", "member m-3 runs engine 0.4.0", "2026-11-28T14:02:00Z"],
    ["MemberStarting", "member m-3 starts", "2026-11-28T14:01:10Z"],
    ["MemberCreated", "member m-3 created", "2026-11-28T14:01:00Z"],
    ["MemberStopped", "member m-2 stopped", "2026-11-28T06:31:00Z"],
    ["IdleStop", "stopped after 900 s with no query", "2026-11-28T06:30:00Z"],
    ["MemberRunning", "member m-2 runs engine 0.4.0", "2026-11-27T09:30:00Z"],
  ].map(([reason, message, at], i) => ({ seq: 6 - i, reason, message, actor: null, at })),
  next_page_token: null,
};

/** The same of a compute that somebody stopped after that. */
const STOPPED_EVENTS = {
  ...EVENTS,
  items: [
    { seq: 7, reason: "Spec", message: "stop asked for", actor: null, at: "2026-11-28T15:20:00Z" },
    ...EVENTS.items,
  ],
};

/** The capability report with `compute` among what the caller may create. */
/** The person's tokens (wireframe tokens.html): one used and far off, one expiring in 4 days, one unused. */
export const TOKENS = {
  items: [
    {
      id: "tok_01jde6x3rgf8xsrbaebxn7q34a",
      name: "airflow-nightly",
      kind: "personal",
      scope: "run",
      prefix: "kpat_9a1c",
      workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37a"],
      created_at: "2026-09-01T09:00:00Z",
      last_used_at: "2026-11-28T02:00:00Z",
      last_used_client: "Airflow 3.1",
      expires_at: "2026-12-02T18:00:00Z",
    },
    {
      id: "tok_01jde6x3rgf8xsrbaebxn7q34b",
      name: "old-notebook",
      kind: "personal",
      scope: "write",
      prefix: "kpat_77de",
      workspaces: [],
      created_at: "2026-10-15T09:00:00Z",
      last_used_at: "2026-10-18T10:30:00Z",
      expires_at: "2027-01-12T09:00:00Z",
    },
    {
      id: "tok_01jde6x3rgf8xsrbaebxn7q34c",
      name: "laptop",
      kind: "cli",
      scope: "write",
      prefix: "kr_cli_0b2f",
      workspaces: [],
      created_at: "2026-11-20T09:00:00Z",
      expires_at: "2027-02-18T09:00:00Z",
    },
  ],
};

/** The organization's service principals (`ServicePrincipal`), by name; `ci-deploy` is data-eng's. */
export const SERVICE_PRINCIPALS = {
  items: [
    {
      id: "sp_01jde6x3rgf8xsrbaebxn7q3aa",
      name: "ci-deploy",
      deactivated: false,
      version: 3,
      created_at: "2026-09-15T09:00:00Z",
    },
    {
      id: "sp_01jde6x3rgf8xsrbaebxn7q3ab",
      name: "legacy-export",
      deactivated: true,
      version: 2,
      created_at: "2026-09-02T09:00:00Z",
    },
    {
      id: "sp_01jde6x3rgf8xsrbaebxn7q3ac",
      name: "superset",
      deactivated: false,
      version: 1,
      created_at: "2026-11-20T09:00:00Z",
    },
  ],
};

/** `ci-deploy`'s tokens: one used, one never used that ends soon. */
export const SERVICE_TOKENS = {
  items: [
    {
      id: "tok_01jde6x3rgf8xsrbaebxn7q3bc",
      name: "github-actions",
      kind: "service",
      scope: "run",
      prefix: "ksat_5be0",
      workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37a"],
      created_at: "2026-09-15T09:05:00Z",
      last_used_at: "2026-11-28T02:00:00Z",
      last_used_client: "krishiv CLI 0.3",
      expires_at: "2027-01-12T09:00:00Z",
    },
    {
      id: "tok_01jde6x3rgf8xsrbaebxn7q3bb",
      name: "staging",
      kind: "service",
      scope: "read",
      prefix: "ksat_c41d",
      workspaces: [],
      created_at: "2026-10-15T09:00:00Z",
      expires_at: "2026-12-02T18:00:00Z",
    },
  ],
};

/** Two rules of `ci-deploy`: a GitHub branch, used, and a cluster's workload with pasted keys and no end. */
export const TRUST_RULES = {
  items: [
    {
      id: "trl_01jde6x3rgf8xsrbaebxn7q3ca",
      provider: "github",
      issuer: "https://token.actions.githubusercontent.com",
      claims: { repository_id: "702913345", repository_owner_id: "1843201", ref: "refs/heads/main" },
      scope: "run",
      workspaces: ["ws_01jde6x3rgf8xsrbaebxn7q37a"],
      token_minutes: 15,
      expires_at: "2027-01-12T09:00:00Z" as string | undefined,
      created_by: { kind: "user", id: "usr_01jde6x3rgf8xsrbaebxn7q35d", name: "Priya Shah" },
      created_at: "2026-10-14T09:00:00Z",
      last_used_at: "2026-11-28T02:00:00Z" as string | undefined,
      keys_pasted: false,
    },
    {
      id: "trl_01jde6x3rgf8xsrbaebxn7q3cb",
      provider: "kubernetes",
      issuer: "https://kubernetes.default.svc.cluster.local",
      claims: { sub: "system:serviceaccount:etl:nightly" },
      scope: "read",
      workspaces: [],
      token_minutes: 60,
      expires_at: undefined,
      created_by: { kind: "user", id: "usr_01jde6x3rgf8xsrbaebxn7q35d", name: "Priya Shah" },
      created_at: "2026-11-02T09:00:00Z",
      last_used_at: undefined,
      keys_pasted: true,
    },
  ],
};

/** The person's credentials: a password, an authenticator app, two passkeys, eight recovery codes left. */
export const CREDENTIALS = {
  items: [
    { id: "cred_01jde6x3rgf8xsrbaebxn7q34a", kind: "password", created_at: "2026-09-01T09:00:00Z" },
    {
      id: "cred_01jde6x3rgf8xsrbaebxn7q34b",
      kind: "passkey",
      name: "MacBook Touch ID",
      created_at: "2026-09-01T09:05:00Z",
      last_used_at: "2026-11-28T08:12:00Z",
    },
    { id: "cred_01jde6x3rgf8xsrbaebxn7q34c", kind: "passkey", name: "YubiKey 5C", created_at: "2026-10-02T10:00:00Z" },
    { id: "cred_01jde6x3rgf8xsrbaebxn7q34d", kind: "totp", created_at: "2026-09-01T09:06:00Z" },
    { id: "cred_01jde6x3rgf8xsrbaebxn7q34e", kind: "recovery", remaining: 8, created_at: "2026-09-01T09:05:00Z" },
  ],
};

/** The person's sessions: this browser, a phone, and the laptop's krishiv login. */
export const MY_SESSIONS = {
  items: [
    {
      id: "ses_01jde6x3rgf8xsrbaebxn7q34a",
      current: false,
      client: "krishiv CLI 0.3",
      address: "10.20.0.14",
      created_at: "2026-11-20T09:00:00Z",
      last_seen_at: "2026-11-27T22:10:00Z",
      expires_at: "2026-12-20T09:00:00Z",
    },
    {
      id: "ses_01jde6x3rgf8xsrbaebxn7q34b",
      current: true,
      client: "Chrome on macOS",
      address: "10.20.0.7",
      created_at: "2026-11-28T08:12:00Z",
      last_seen_at: "2026-11-28T17:40:00Z",
      expires_at: "2026-12-28T08:12:00Z",
    },
    {
      id: "ses_01jde6x3rgf8xsrbaebxn7q34c",
      current: false,
      client: "Safari on iPhone",
      address: "192.0.2.44",
      created_at: "2026-11-25T19:00:00Z",
      last_seen_at: "2026-11-26T07:30:00Z",
      expires_at: "2026-12-25T19:00:00Z",
    },
  ],
};

/** The organization's people (`Person`), by name: the signed-in admin (`m-1`, as `ME`),
 * one invited, one suspended, one who needs a new sign-in; teams, direct workspace roles and last sign-in. */
export const PEOPLE = {
  items: [
    {
      id: "m-1",
      name: "Asha Rao",
      email: "asha@example.com",
      state: "active",
      needs_reset: false,
      version: 3,
      created_at: "2026-09-01T09:00:00Z",
      last_sign_in_at: "2026-11-28T08:10:00Z",
      teams: [{ id: "team_01jde6x3rgf8xsrbaebxn7q36a", name: "platform" }],
      workspaces: [
        { id: "ws_01jde6x3rgf8xsrbaebxn7q37b", name: "samples", role: "member" },
        { id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "admin" },
      ],
    },
    {
      id: "usr_01jde6x3rgf8xsrbaebxn7q35b",
      name: "Lena Fischer",
      email: "lena.fischer@example.com",
      state: "deactivated",
      needs_reset: false,
      version: 5,
      created_at: "2026-09-12T09:00:00Z",
      last_sign_in_at: "2026-11-12T16:00:00Z",
      teams: [{ id: "team_01jde6x3rgf8xsrbaebxn7q36b", name: "data-eng" }],
      workspaces: [{ id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "operator" }],
    },
    {
      id: "usr_01jde6x3rgf8xsrbaebxn7q35c",
      name: "Meera Kapoor",
      email: "meera.kapoor@example.com",
      state: "pending",
      needs_reset: false,
      version: 1,
      created_at: "2026-11-25T09:00:00Z",
      teams: [{ id: "team_01jde6x3rgf8xsrbaebxn7q36c", name: "analytics" }],
      workspaces: [{ id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "viewer" }],
    },
    {
      id: "usr_01jde6x3rgf8xsrbaebxn7q35d",
      name: "Priya Shah",
      email: "priya.shah@example.com",
      state: "active",
      needs_reset: true,
      version: 2,
      created_at: "2026-10-03T09:00:00Z",
      last_sign_in_at: "2026-11-27T21:30:00Z",
      teams: [
        { id: "team_01jde6x3rgf8xsrbaebxn7q36c", name: "analytics" },
        { id: "team_01jde6x3rgf8xsrbaebxn7q36b", name: "data-eng" },
      ],
      workspaces: [],
    },
  ],
};

/** What Priya Shah owns (`GET /api/v1/org/people/{person}/owned`): a job and a compute in acme, a job in a
 * workspace the first page of workspaces does not hold; nobody else owns anything. */
export const OWNED = {
  items: [
    {
      id: "job_01jde6x3rgf8xsrbaebxn7q38a",
      kind: "job",
      name: "nightly-stats",
      workspace: "ws_01jde6x3rgf8xsrbaebxn7q37a",
    },
    {
      id: "cmp_01jde6x3rgf8xsrbaebxn7q38b",
      kind: "compute",
      name: "etl-m",
      workspace: "ws_01jde6x3rgf8xsrbaebxn7q37a",
    },
    { id: "job_01jde6x3rgf8xsrbaebxn7q38c", kind: "job", name: "archive", workspace: "ws_01jde6x3rgf8xsrbaebxn7q39z" },
  ],
};

/** The organization's teams (`Team`), by name; the members of each match the people's `teams`. */
export const TEAMS = {
  items: [
    {
      id: "team_01jde6x3rgf8xsrbaebxn7q36c",
      name: "analytics",
      member_count: 2,
      workspaces: [{ id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "viewer" }],
      version: 2,
      created_at: "2026-10-01T09:00:00Z",
    },
    {
      id: "team_01jde6x3rgf8xsrbaebxn7q36b",
      name: "data-eng",
      member_count: 3,
      workspaces: [
        { id: "ws_01jde6x3rgf8xsrbaebxn7q37b", name: "samples", role: "admin" },
        { id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "operator" },
      ],
      version: 4,
      created_at: "2026-09-15T09:00:00Z",
    },
    {
      id: "team_01jde6x3rgf8xsrbaebxn7q36d",
      name: "on-call",
      member_count: 0,
      workspaces: [],
      version: 1,
      created_at: "2026-11-20T09:00:00Z",
    },
    {
      id: "team_01jde6x3rgf8xsrbaebxn7q36a",
      name: "platform",
      member_count: 1,
      workspaces: [{ id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme", role: "admin" }],
      version: 1,
      created_at: "2026-09-01T09:00:00Z",
    },
  ],
};

const budget = (id: string, name: string, scope: object, more: object = {}) => ({
  id,
  name,
  scope,
  scope_state: "active",
  unit: "core_hours",
  amount: 4000,
  thresholds: [50, 80, 100],
  forecast: true,
  anomaly: true,
  on_exceeded: "alert",
  include_jobs: false,
  destination_ids: [],
  created_at: "2026-11-02T09:00:00Z",
  version: 1,
  ...more,
});
/** `GET …/budgets` of acme as an admin reads it: one budget of each scope, one for each way a month can stand. */
export const BUDGETS = {
  items: [
    budget(
      "bud_etl",
      "etl-m cost",
      { kind: "compute", id: "cmp-1" },
      { scope_name: "etl-m", unit: "cost", amount: 500_000 },
    ),
    budget(
      "bud_nightly",
      "Nightly project",
      { kind: "tag", key: "project", value: "nightly" },
      { scope_state: "not_declared", amount: 900 },
    ),
    budget(
      "bud_team",
      "Team data-eng",
      { kind: "team", id: "team_01jde6x3rgf8xsrbaebxn7q36b" },
      { scope_name: "data-eng", amount: 2000, version: 3 },
    ),
    budget("bud_all", "Everything", { kind: "workspace" }, { amount: 12_000 }),
  ],
};
const budgetStatus = (budget_id: string, more: object) => ({
  budget_id,
  month: "2026-11",
  state: "ok",
  cores_missing_sizes: [] as string[],
  cost_missing_sizes: [] as string[],
  alerts: [] as object[],
  stopping_since: null as string | null,
  cancelled: 0,
  failed: 0,
  not_cancellable: 0,
  last_cancel_at: null as string | null,
  without_statement: 0,
  no_progress: [] as string[],
  ...more,
});
const budgetAlert = (kind: string, at: string, more: object = {}) => ({
  month: "2026-11",
  kind,
  sent: false,
  at,
  ...more,
});
/** `GET …/budgets/{budget}/status` of each: no rate for a size, on its way over, over, and under. */
export const BUDGET_STATUS = [
  budgetStatus("bud_etl", {
    state: "incomplete",
    cost_missing_sizes: ["M"],
    alerts: [budgetAlert("incomplete", "2026-11-03T00:20:00Z")],
  }),
  budgetStatus("bud_nightly", {
    spent: 851,
    forecast: 932,
    forecast_date: "2026-11-30",
    alerts: [
      budgetAlert("forecast", "2026-11-27T00:20:00Z"),
      budgetAlert("threshold", "2026-11-25T11:05:00Z", { threshold: 80 }),
      budgetAlert("anomaly", "2026-11-18T00:20:00Z", { day: "2026-11-17" }),
      budgetAlert("threshold", "2026-11-17T08:40:00Z", { threshold: 50 }),
    ],
  }),
  budgetStatus("bud_team", {
    spent: 2140,
    forecast: 2260,
    alerts: [budgetAlert("threshold", "2026-11-26T15:30:00Z", { threshold: 100 })],
  }),
  budgetStatus("bud_all", { spent: 5880, forecast: 6310 }),
];
/** `GET /api/v1/org/cost-tags`. */
export const COST_TAGS = {
  keys: [{ key: "project", description: "The project a job or a compute belongs to." }, { key: "cost_center" }],
  built_in: ["query_tag"],
  version: 2,
};

const teamMember = (p: { id: string; name: string; email: string }, added_at: string) => ({
  id: p.id,
  principal: { id: p.id, kind: "person", name: p.name },
  name: p.name,
  email: p.email,
  added_at,
});
const person = (name: string) => {
  const p = PEOPLE.items.find((x) => x.name === name);
  if (!p) throw new Error(`no stub person ${name}`);
  return p;
};

/** Each team's members (`GET …/teams/{team}/members`, the server's order: name, id); data-eng has a service
 * principal beside its people. */
type TeamMember = Omit<ReturnType<typeof teamMember>, "email"> & { email?: string };
export const TEAM_MEMBERS: Record<string, { items: TeamMember[] }> = {
  team_01jde6x3rgf8xsrbaebxn7q36a: { items: [teamMember(person("Asha Rao"), "2026-09-01T09:00:00Z")] },
  team_01jde6x3rgf8xsrbaebxn7q36b: {
    items: [
      {
        id: "sp_01jde6x3rgf8xsrbaebxn7q3aa",
        principal: { id: "sp_01jde6x3rgf8xsrbaebxn7q3aa", kind: "service_principal", name: "ci-deploy" },
        name: "ci-deploy",
        added_at: "2026-10-10T09:00:00Z",
      },
      teamMember(person("Lena Fischer"), "2026-09-15T09:00:00Z"),
      teamMember(person("Priya Shah"), "2026-10-03T09:00:00Z"),
    ],
  },
  team_01jde6x3rgf8xsrbaebxn7q36c: {
    items: [
      teamMember(person("Meera Kapoor"), "2026-11-25T09:00:00Z"),
      teamMember(person("Priya Shah"), "2026-10-03T09:00:00Z"),
    ],
  },
};

/** Who is in acme (`GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members`): three people, two teams and a service principal. */
export const WS_MEMBERS = {
  items: [
    teamMember(person("Asha Rao"), "2026-09-01T09:00:00Z"),
    ...["analytics", "data-eng"].map((name) => {
      const t = TEAMS.items.find((x) => x.name === name);
      if (!t) throw new Error(`no stub team ${name}`);
      return { id: t.id, principal: { id: t.id, kind: "team", name }, name, added_at: "2026-10-01T09:00:00Z" };
    }),
    {
      id: "sp_01jde6x3rgf8xsrbaebxn7q3aa",
      principal: { id: "sp_01jde6x3rgf8xsrbaebxn7q3aa", kind: "service_principal", name: "ci-deploy" },
      name: "ci-deploy",
      added_at: "2026-10-10T09:00:00Z",
    },
    teamMember(person("Lena Fischer"), "2026-09-15T09:00:00Z"),
    teamMember(person("Meera Kapoor"), "2026-11-25T09:00:00Z"),
  ],
};

/** A person who is in acme only through the group data-eng: listed when team members are asked for. */
export const THROUGH_TEAM = {
  ...teamMember(person("Priya Shah"), "2026-10-03T09:00:00Z"),
  through: WS_MEMBERS.items.filter((x) => x.name === "data-eng").map((x) => x.principal),
};

/** A service principal that is not a member of acme. */
export const NIGHTLY = { id: "sp_01jde6x3rgf8xsrbaebxn7q3ad", kind: "service_principal", name: "nightly-load" };
/** An agent of acme: only the search of the workspace, which the Share dialog uses, answers agents. */
const FORECASTER = { id: "agt_01jde6x3rgf8xsrbaebxn7q3ae", kind: "agent", name: "forecaster" };
/** The principal picker over the organization (`GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/principals`): the active people, the teams with an
 * active person and the service principals whose name or address starts with `q`, at most 20. */
function found(query: URLSearchParams): { items: { id: string; kind: string; name: string; email?: string }[] } {
  const q = (query.get("q") ?? "").toLowerCase();
  const all: { id: string; kind: string; name: string; email?: string }[] = [
    ...PEOPLE.items
      .filter((p) => p.state === "active")
      .map((p) => ({ id: p.id, kind: "person", name: p.name, email: p.email })),
    ...TEAMS.items.filter((t) => t.member_count > 0).map((t) => ({ id: t.id, kind: "team", name: t.name })),
    { id: "sp_01jde6x3rgf8xsrbaebxn7q3aa", kind: "service_principal", name: "ci-deploy" },
    query.get("scope") === "organization" ? NIGHTLY : FORECASTER,
  ];
  const starts = (text: string | undefined) => text?.toLowerCase().startsWith(q) ?? false;
  return { items: all.filter((p) => starts(p.name) || starts(p.email)).slice(0, 20) };
}

const bound = (name: string, roles: string[]) => {
  const mb = WS_MEMBERS.items.find((x) => x.name === name);
  if (!mb) throw new Error(`no stub member ${name}`);
  return { id: mb.id, principal: mb.principal, name, roles };
};
/** The roles bound in acme; Dana Ito is an organization admin without a membership. */
export const WS_ROLES = {
  items: [
    bound("Asha Rao", ["admin"]),
    bound("analytics", ["viewer"]),
    bound("data-eng", ["operator"]),
    bound("Meera Kapoor", ["viewer"]),
    {
      id: "usr_01jde6x3rgf8xsrbaebxn7q35e",
      principal: { id: "usr_01jde6x3rgf8xsrbaebxn7q35e", kind: "person", name: "Dana Ito" },
      name: "Dana Ito",
      roles: ["org_admin"],
    },
  ],
};

/** `GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants?object=table/main.ops.readings`: a direct row with an end, an inherited and a role row, one warning. */
export const GRANTS = {
  owner: WS_MEMBERS.items[0]?.principal,
  items: [
    {
      grantee: bound("data-eng", []).principal,
      verb: "WRITE",
      kind: "",
      source: "direct",
      expires_at: "2026-12-31T17:00:30Z",
    },
    {
      grantee: bound("analytics", []).principal,
      verb: "READ",
      kind: "",
      source: { inherited_from: "schema/main.ops" },
    },
    { grantee: bound("Asha Rao", []).principal, verb: "MANAGE", kind: "", source: { role: "admin" } },
  ],
  warnings: [{ code: "parent_not_visible", grantee: bound("data-eng", []).principal }],
};

/** `access:explain`'s answer: a member holding the admin or operator role may, a viewer holds READ only. */
export const explained = (sent: { principal: string; verb: string; object: string }) => {
  const link = { object: "schema/main.ops", verb: "READ", held_by: "team", through: "analytics" };
  return sent.verb === "READ"
    ? { allowed: true, chain: [link] }
    : { allowed: false, chain: [link, { object: sent.object, verb: sent.verb, held_by: "missing" }] };
};

/** `:reset-credentials`' answer: the reset link, shown once, good 7 days. */
export const RESET_CODE = {
  code: "rst-priya",
  url: "https://console.example.com/invite/rst-priya",
  expires_at: "2026-12-08T09:00:00Z",
};

/** `POST /api/v1/org/people`'s answer for a `NewPerson`: the pending person and their invitation (7 days on). */
export const addedPerson = (sent: { name: string; email: string }) => ({
  person: {
    id: `usr_${sent.email.replace(/\W/g, "")}`,
    name: sent.name,
    email: sent.email,
    state: "pending",
    needs_reset: false,
    version: 1,
    created_at: NOW,
    teams: [],
    workspaces: [],
  },
  invitation: {
    code: `inv-${sent.email}`,
    url: `https://console.example.com/invite/inv-${sent.email.replace(/\W/g, "")}`,
    expires_at: "2026-12-05T17:41:00Z",
  },
});

// The catalog tree: two catalogs; main has two schemas; sales holds a table named with a reserved word
// (inserted quoted), a view and a function (a leaf).
const CATALOG_ROW = { owner: "usr_asha", created_at: "2026-11-02T09:00:00Z", version: 1 };
export const CATALOGS = {
  items: [
    { id: "cat_main", name: "main", kind: "managed", comment: "The workspace's own tables.", ...CATALOG_ROW },
    { id: "cat_samples", name: "samples", kind: "foreign", comment: null, ...CATALOG_ROW },
  ],
};
export const SCHEMAS: Record<string, unknown> = {
  cat_main: {
    items: [
      { id: "sch_sales", catalog_id: "cat_main", name: "sales", personal_of: null, comment: null, ...CATALOG_ROW },
      { id: "sch_ops", catalog_id: "cat_main", name: "ops", personal_of: null, comment: null, ...CATALOG_ROW },
    ],
  },
  cat_samples: { items: [] },
};

/** The workspace's governed tags: one with a list of values, one that takes none. */
export const TAGS = {
  items: [
    {
      id: "tag_level",
      key: "sensitivity",
      allowed_values: ["public", "internal", "personal data"],
      description: "How careful to be with the data.",
      owner: { kind: "person", id: "usr_asha", name: "Asha Rao" },
      created_by: { kind: "person", id: "usr_asha", name: "Asha Rao" },
      created_at: "2026-11-02T09:00:00Z",
      updated_at: "2026-11-20T09:00:00Z",
      version: 3,
    },
    {
      id: "tag_reviewed",
      key: "reviewed",
      allowed_values: [],
      owner: { kind: "person", id: "usr_ben", name: "Ben Ito" },
      created_by: { kind: "person", id: "usr_ben", name: "Ben Ito" },
      created_at: "2026-11-02T09:00:00Z",
      updated_at: "2026-11-02T09:00:00Z",
      version: 1,
    },
  ],
} satisfies { items: components["schemas"]["Tag"][] };
/** Where the tag with values is: a table, and one column of another. The list gives an object's last name only. */
export const TAGGED = {
  items: [
    {
      id: "tga_order",
      tag: "tag_level",
      key: "sensitivity",
      object: "table/tbl_order",
      name: "order",
      value: "internal",
      assigned_by: { kind: "person", id: "usr_asha", name: "Asha Rao" },
      assigned_at: "2026-11-20T09:00:00Z",
    },
    {
      id: "tga_email",
      tag: "tag_level",
      key: "sensitivity",
      object: "view/tbl_people",
      name: "people",
      column: "email",
      value: "personal data",
      assigned_by: { kind: "person", id: "usr_ben", name: "Ben Ito" },
      assigned_at: "2026-11-21T09:00:00Z",
    },
  ],
} satisfies components["schemas"]["TagAssignmentPage"];
/** What the tag's policies do: a mask for one value that leaves a team out, and a row filter for every value. */
export const TAG_POLICIES = {
  items: [
    {
      id: "tgp_mask",
      tag: "tag_level",
      key: "sensitivity",
      kind: "mask",
      value: "personal data",
      expression: "concat(left(col, 2), '***')",
      except_teams: [{ kind: "team", id: "team_01jde6x3rgf8xsrbaebxn7q36c", name: "analytics" }],
      created_by: { kind: "person", id: "usr_asha", name: "Asha Rao" },
      created_at: "2026-11-22T09:00:00Z",
    },
    {
      id: "tgp_rows",
      tag: "tag_level",
      key: "sensitivity",
      kind: "row_filter",
      expression: "array_contains(:groups, region)",
      except_teams: [],
      created_by: { kind: "person", id: "usr_ben", name: "Ben Ito" },
      created_at: "2026-11-23T09:00:00Z",
    },
  ],
} satisfies { items: components["schemas"]["TagPolicy"][] };

/** The workspace's compute policies: a team's, a service principal's, and one for someone who is no member. */
export const COMPUTE_POLICIES = {
  items: [
    {
      id: "cpl_01jde6x3rgf8xsrbaebxn7q3b1",
      subject: "team_01jde6x3rgf8xsrbaebxn7q36c",
      sizes_allowed: ["XS", "S"],
      idle_min: 300,
      idle_max: 3600,
      never_allowed: false,
      max_computes: 5,
      profiles_allowed: ["sql", "notebook"],
      version: 3,
    },
    {
      id: "cpl_01jde6x3rgf8xsrbaebxn7q3b2",
      subject: "sp_01jde6x3rgf8xsrbaebxn7q3aa",
      max_size: "S",
      never_allowed: true,
      max_computes: 1,
      version: 1,
    },
    // Not a member of the workspace: the page has only its id.
    { id: "cpl_01jde6x3rgf8xsrbaebxn7q3b3", subject: NIGHTLY.id, idle_max: 900, never_allowed: false, version: 1 },
  ],
};
/** The computes outside their owner's policy (`ComputeComplianceList`); the ids are plain UUIDs. */
export const COMPUTE_BREAKS = {
  items: [
    {
      compute_id: "0193c4d1-7a10-7c3e-9b1f-2f3a4b5c6d7e",
      name: "analytics-wh",
      owner_principal: "0193c4d1-7a10-7c3e-9b1f-2f3a4b5c6d80",
      violations: ["size", "never_stops"],
    },
  ],
};

/** The workspace's webhooks: one that sends, one the retries stopped, one paused because its owner left. */
const webhookRow = { owner: "usr_asha", created_at: "2026-11-02T09:00:00Z", updated_at: "2026-11-20T09:00:00Z" };
export const WEBHOOKS = {
  items: [
    {
      id: "whk_deploys",
      name: "deploys",
      url: "https://hooks.acme.example/krishiv",
      events: ["run.state", "table.committed"],
      state: "active",
      state_reason: null,
      version: 3,
      ...webhookRow,
    },
    {
      id: "whk_pager",
      name: "pager",
      url: "https://pager.acme.example/in/etl",
      events: ["run.state", "beta.signal"],
      state: "failing",
      state_reason: "retries_exhausted",
      version: 7,
      ...webhookRow,
    },
    {
      id: "whk_audit",
      name: "audit_feed",
      url: "https://audit.acme.example/events",
      events: ["grant.changed", "grant.revoked", "role.changed"],
      state: "paused",
      state_reason: "owner_gone",
      version: 2,
      ...webhookRow,
      owner: "usr_left",
    },
  ],
};

/** The secrets Asha owns or may use (`GET /api/v1/w/{ws}/secrets`): no answer holds a value. */
export const SECRETS = {
  items: [
    {
      id: "sec_git",
      schema_id: "sch_sales",
      name: "git_token",
      full_name: "main.sales.git_token",
      kind: "git_credential",
      host: "github.com",
      owner: "usr_asha",
      comment: "Reads the sales repository.",
      current_version: 2,
      rotated_at: "2026-11-20T09:00:00Z",
      created_at: "2026-11-02T09:00:00Z",
      updated_at: "2026-11-20T09:00:00Z",
      version: 4,
    },
    {
      id: "sec_pg",
      schema_id: "sch_ops",
      name: "pg_password",
      full_name: "main.ops.pg_password",
      kind: "generic",
      host: null,
      owner: "usr_ben",
      comment: null,
      current_version: 1,
      rotated_at: null,
      created_at: "2026-11-02T09:00:00Z",
      updated_at: "2026-11-02T09:00:00Z",
      version: 1,
    },
  ],
} satisfies components["schemas"]["SecretList"];
const object = (id: string, kind: string, name: string, details: Record<string, unknown> = {}) => ({
  id,
  schema_id: "sch_sales",
  kind,
  name,
  full_name: `main.sales.${name}`,
  comment: null,
  updated_at: "2026-12-10T09:00:00Z",
  details,
  ...CATALOG_ROW,
});
export const OBJECTS: Record<string, unknown> = {
  sch_sales: {
    items: [
      object("tbl_order", "table", "order", { format: "iceberg" }),
      object("vw_daily", "view", "daily totals"),
      object("fun_tax", "function", "tax"),
    ],
  },
  sch_ops: { items: [] },
};
// `GET …/catalogs/{cat}` and `GET …/schemas/{sch}` by id: the list rows above.
export const CATALOG_BY_ID: Record<string, unknown> = Object.fromEntries(CATALOGS.items.map((c) => [c.id, c]));
export const SCHEMA_BY_ID: Record<string, unknown> = Object.fromEntries(
  Object.values(SCHEMAS).flatMap((l) => (l as { items: { id: string }[] }).items.map((x) => [x.id, x])),
);
export const OBJECT_ORDER = {
  id: "tbl_order",
  schema_id: "sch_sales",
  kind: "table",
  name: "order",
  full_name: "main.sales.order",
  owner: "usr_asha",
  comment: "One row per order.",
  created_at: "2026-11-02T09:00:00Z",
  updated_at: "2026-12-10T09:00:00Z",
  version: 1,
  details: { format: "iceberg", managed: true, location: "s3://acme-data/main/sales/order", size_bytes: 2_500_000 },
  columns: [
    { name: "order_id", type: "bigint", nullable: false, comment: "The order's key.", masked: false },
    { name: "amount", type: "decimal(12,2)", nullable: true, comment: null, masked: false },
  ],
};

/** The answers a catalog page needs beside the tree: the lookup of its name, and what the object itself reads. */
export const lookedUp = (id: string, kind: string, full_name: string): Overrides => ({
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": { json: { items: [{ id, kind, full_name }] } },
});
/** What the search by part of a name answers: `[id, kind, full_name]` each. */
export const searched = (more: boolean, ...names: [id: string, kind: string, full_name: string][]): Overrides => ({
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/search": {
    json: { items: names.map(([id, kind, full_name]) => ({ id, kind, full_name })), more },
  },
});
/** A schema's page for a person with MANAGE on it: its grants and the grant form show. */
export const SCHEMA_PAGE: Overrides = {
  ...lookedUp("sch_sales", "schema", "main.sales"),
  "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
};
export const VOLUME_PAGE: Overrides = {
  ...lookedUp("vol_landing", "volume", "main.raw.landing"),
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/vol_landing": {
    json: {
      ...OBJECT_ORDER,
      id: "vol_landing",
      kind: "volume",
      name: "landing",
      full_name: "main.raw.landing",
      comment: null,
      details: { managed: true },
      columns: [],
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_landing/files": {
    json: {
      files: [
        {
          file_id: "fil_1",
          path: "readme.txt",
          size: 2048,
          version: 1,
          modified_at: "2026-11-27T09:30:00Z",
        },
      ],
      folders: ["incoming/"],
    },
  },
};
/** A metric view as a person with READ on it sees it: its definition, and the one source they may see. */
export const METRIC_VIEW = {
  ...OBJECT_ORDER,
  id: "mv_sales",
  kind: "metric_view",
  name: "sales_metrics",
  full_name: "main.sales.sales_metrics",
  comment: "Sales, measured one way.",
  details: {
    spec_version: "1.1",
    dimension_count: 2,
    measure_count: 2,
    source: {
      type: "asset",
      text: "main.sales.order",
      objects: [{ id: "tbl_order", full_name: "main.sales.order" }],
    },
    filter: "amount > 0",
    dimensions: [
      { name: "Order month", expr: "date_trunc('MONTH', order_date)" },
      { name: "region", expr: "region" },
    ],
    measures: [
      { name: "Revenue", expr: "sum(amount)" },
      { name: "order_count", expr: "count(1)" },
    ],
    yaml: "version: 1.1\nsource: main.sales.order\nfilter: amount > 0\n",
  },
  columns: [
    { name: "order_month", type: "timestamp", nullable: true, comment: null, masked: false, field: "Order month" },
    { name: "region", type: "string", nullable: true, comment: null, masked: false, field: "region" },
    {
      name: "revenue",
      type: "decimal(22,2)",
      nullable: true,
      comment: null,
      masked: false,
      field: "Revenue",
      measure: true,
    },
    {
      name: "order_count",
      type: "bigint",
      nullable: true,
      comment: null,
      masked: false,
      field: "order_count",
      measure: true,
    },
  ],
};
export const METRIC_VIEW_PAGE: Overrides = {
  ...lookedUp("mv_sales", "metric_view", "main.sales.sales_metrics"),
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/mv_sales": { json: METRIC_VIEW },
};
/** A view and a function as a person who may read, run and manage them sees them. */
export const VIEW = {
  ...OBJECT_ORDER,
  id: "vw_daily",
  kind: "view",
  name: "daily_totals",
  full_name: "main.sales.daily_totals",
  comment: "Sales by day.",
  details: {
    security: "definer",
    dialects: {
      duckdb: "SELECT day, sum(amount) FROM main.sales.order GROUP BY ALL",
      spark: "SELECT day, sum(amount) AS total\nFROM main.sales.order\nGROUP BY day",
    },
  },
};
export const VIEW_READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/vw_daily";
export const VIEW_PAGE: Overrides = {
  ...lookedUp("vw_daily", "view", "main.sales.daily_totals"),
  [VIEW_READ]: { json: VIEW },
};
export const FUNCTION = {
  ...OBJECT_ORDER,
  id: "fun_tax",
  kind: "function",
  name: "tax",
  full_name: "main.sales.tax",
  comment: "The tax on an amount.",
  columns: undefined,
  details: {
    language: "sql",
    security: "invoker",
    signature: { params: [{ name: "amount", type: "decimal(12,2)" }], returns: "decimal(12,2)" },
    body: "amount * 0.21",
  },
};
export const FUNCTION_READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/fun_tax";
export const FUNCTION_PAGE: Overrides = {
  ...lookedUp("fun_tax", "function", "main.sales.tax"),
  [FUNCTION_READ]: { json: FUNCTION },
};
/** The Files page: the volumes of two schemas, and the files of `main.raw.landing`. */
const volume = (id: string, schema: string, name: string) => ({
  ...object(id, "volume", name, { managed: true }),
  full_name: `main.${schema}.${name}`,
});
/** A request the server refuses, in its own error shape. */
export const refusal = (status: number, code: string) => ({
  status,
  json: { error: { code, message: code, support_id: `stub-${status}` } },
});
/** The lookup of the person's own volume, as the Files page asks it. */
export const MY_FILES_LOOKUP = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup?name=me.files&kind=volume";
/** Two volumes, and a person without one of their own. */
export const FILES_PAGE: Overrides = {
  ...VOLUME_PAGE,
  [MY_FILES_LOOKUP]: refusal(404, "not_found"),
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales/objects": {
    json: { items: [volume("vol_invoices", "sales", "invoices")] },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_ops/objects": {
    json: { items: [volume("vol_landing", "raw", "landing")] },
  },
};
/** The person's own volume, still empty, and in the walk too, beside another person's (an admin sees both). */
export const MY_FILES_PAGE: Overrides = {
  ...FILES_PAGE,
  [MY_FILES_LOOKUP]: { json: { items: [{ id: "vol_mine", kind: "volume", full_name: "users.asha.files" }] } },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup?name=users.asha.files&kind=volume": {
    json: { items: [{ id: "vol_mine", kind: "volume", full_name: "users.asha.files" }] },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_ops/objects": {
    json: {
      items: [
        volume("vol_landing", "raw", "landing"),
        { ...volume("vol_ben", "ben", "files"), full_name: "users.ben.files" },
        { ...volume("vol_mine", "asha", "files"), full_name: "users.asha.files" },
      ],
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/vol_mine": {
    json: {
      ...OBJECT_ORDER,
      id: "vol_mine",
      kind: "volume",
      name: "files",
      full_name: "users.asha.files",
      columns: [],
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_mine/files": { json: { files: [], folders: [] } },
};
/** What two teams were given on a table, a volume and a secret (the secret has no page to open). */
export const SHARED_PAGE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/shared": {
    json: {
      items: [
        { id: "g1", object: "table/tbl_order", name: "main.sales.order", verb: "READ" },
        { id: "g2", object: "table/tbl_order", name: "main.sales.order", verb: "WRITE" },
        { id: "g3", object: "volume/vol_landing", name: "main.raw.landing", verb: "READ" },
        { id: "g4", object: "secret/sec_smtp", name: "smtp", verb: "READ", expires_at: "2027-01-31T09:00:00Z" },
      ].map((x) => ({
        ...x,
        kind: "",
        grantee: { kind: "group", id: "grp_eng", name: "data-eng" },
        granted_by: { kind: "person", id: "usr_meera", name: "Meera Kapoor" },
        granted_at: "2026-11-20T09:00:00Z",
      })),
    },
  },
};
/** Two requests that wait for the caller, and two of the caller's own. */
const accessRequest = (id: string, object: string, name: string, verbs: string[], more: object = {}) => ({
  id,
  object,
  name,
  verbs,
  requester: { kind: "person", id: "usr_ravi", name: "Ravi Shah" },
  message: "",
  state: "open",
  created_at: "2026-11-20T09:00:00Z",
  version: 1,
  ...more,
});
const MINE = { requester: { kind: "person", id: ME.id, name: ME.name } };
export const ACCESS_REQUESTS_PAGE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access-requests": {
    json: {
      items: [
        accessRequest("arq_1", "notebook/nb_health", "fleet-health", ["READ", "RUN"], {
          message: "I am on call this week and need to run the health checks.",
        }),
        accessRequest("arq_2", "dashboard/dash_sales", "Sales overview", ["READ"]),
        accessRequest("arq_3", "saved_query/sqry_churn", "churn by region", ["READ"], MINE),
        accessRequest("arq_4", "dashboard/dash_ops", "Operations", ["READ", "WRITE"], {
          ...MINE,
          state: "approved",
          decided_by: { kind: "person", id: "usr_meera", name: "Meera Kapoor" },
          decided_at: "2026-11-21T09:00:00Z",
          version: 2,
        }),
      ],
    },
  },
};
/** A workspace without a volume. */
export const NO_VOLUMES: Overrides = {
  [MY_FILES_LOOKUP]: refusal(404, "not_found"),
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales/objects": { json: { items: [] } },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_ops/objects": { json: { items: [] } },
};
/** A dropped schema with a table dropped with it, and a table on its own whose name was taken since. */
export const DROPPED_PAGE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": {
    json: {
      retention_days: 7,
      items: [
        ["sch_old", "schema", "main.archive", "cat_main", null, 1, false],
        ["tbl_old", "table", "main.archive.orders", "sch_old", "sch_old", 0, false],
        ["tbl_tmp", "table", "main.ops.tmp", "sch_ops", null, 0, true],
      ].map(([id, kind, name, parent_id, within, children, name_taken]) => ({
        id,
        kind,
        name,
        dropped_at: "2026-11-27T09:30:00Z",
        dropped_by: "usr_asha",
        dropped_by_name: "Asha Rao",
        purge_after: "2026-12-04T09:30:00Z",
        parent_id,
        parent_dropped: within !== null,
        within,
        children,
        grants: 1,
        name_taken,
        purge_rows: Number(children) + 1,
        purge_bytes: 2048,
      })),
    },
  },
};

/** A connection that was tested and holds a session. */
export const EXTERNAL: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections/con_crm": {
    json: {
      id: "con_crm",
      name: "crm_pg",
      kind: "postgres",
      options: { host: "db.example.com", port: 5432, database: "app", user: "reader" },
      secret_refs: { password: "main.app.crm_pw" },
      owner: "usr_asha",
      created_at: NOW,
      version: 1,
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections/con_crm/capabilities": {
    json: {
      checked_at: NOW,
      server_version: "16.4",
      can_query: { ok: true },
      can_replicate: { ok: false, reason: "Logical decoding is off.", fix: "Set wal_level to logical." },
      can_fresh_read: { ok: false },
      can_sync: { ok: false },
      warnings: ["This user can write to every table."],
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections/con_crm/sessions": {
    json: { items: [{ id: "ses_1", compute: null, kind: "listing", slots: 1, granted_at: NOW }] },
  },
};

/** The slots of con_crm's server: one that runs out of log, one nobody reads, one that was never checked. */
export const SLOTS: Overrides = {
  ...EXTERNAL,
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/cdc/slots": {
    json: {
      items: [
        {
          id: "slt_billing",
          connection_id: "con_crm",
          slot_name: "billing_export",
          origin: "watched",
          state: "active",
          active: true,
          checked_at: NOW,
          created_at: NOW,
          wal_status: "extended",
          wal_bound: 100 * 2 ** 30,
          safe_wal_size: 12 * 2 ** 30,
          retained_wal_bytes: 88 * 2 ** 30,
          wal_rate: 8 * 2 ** 20,
        },
        {
          id: "slt_old",
          connection_id: "con_crm",
          slot_name: "old_reports",
          origin: "watched",
          state: "idle",
          active: false,
          checked_at: NOW,
          created_at: NOW,
          wal_status: "reserved",
          wal_bound: null,
          retained_wal_bytes: 3 * 2 ** 30,
        },
        {
          id: "slt_new",
          connection_id: "con_crm",
          slot_name: "search_index",
          origin: "watched",
          state: "created",
          created_at: NOW,
        },
        {
          id: "slt_other",
          connection_id: "con_other",
          slot_name: "elsewhere",
          origin: "watched",
          state: "created",
          created_at: NOW,
        },
      ],
    },
  },
};

// The Queries pages against the served `GET …/queries` (`QueryRecord`): two live and five ended, Asha's own
// and Priya's on etl-m (seen with Monitor there). `GET …/queries` filters them by the call's parameters as the
// server does: `person` and `compute` are ids, `status` one state or none (live first).
type QueryRecord = components["schemas"]["QueryRecord"];
const ASHA_ID = ME.id;
const PRIYA = "usr_01jde6x3rgf8xsrbaebxn7q3pr";
const LIVE = ["queued", "running"];
/** One served `QueryRecord` with the stub's defaults (Asha's, on cmp-2): `phase` follows `state`, `id` the key. */
export const queryRow = (
  over: Partial<QueryRecord> & Pick<QueryRecord, "query_id" | "state" | "statement_text" | "submitted_at">,
): QueryRecord => {
  const r: QueryRecord = {
    id: "",
    phase: LIVE.includes(over.state) ? "live" : "history",
    compute_id: "cmp-2",
    session_id: "s-1",
    member_id: "mem-1",
    source: "sql_editor",
    principal_id: ASHA_ID,
    principal_kind: "person",
    principal_name: "Asha Rao",
    started_at: null,
    ended_at: null,
    wall_ns: null,
    rows_read: null,
    bytes_scanned: null,
    error_class: null,
    reported_by: "platform",
    statement_hidden: false,
    ...over,
  };
  return { ...r, id: [r.compute_id, r.session_id, r.query_id].join("/") };
};
const q = queryRow;
const MS = 1_000_000;
export const QUERIES = [
  q({
    query_id: "q_run1",
    state: "running",
    compute_id: "cmp-1",
    session_id: "s-9",
    statement_text:
      "INSERT INTO main.ops.daily_device_stats SELECT date(taken_at), device_id FROM samples.fleet.readings",
    source: "job_run",
    principal_id: PRIYA,
    principal_name: "Priya Shah",
    submitted_at: "2026-11-28T17:40:00Z",
    started_at: "2026-11-28T17:40:18Z",
  }),
  q({
    query_id: "q_wait1",
    state: "queued",
    compute_id: "cmp-1",
    statement_text: "SELECT region, percentile(temp_c, 0.95) FROM samples.fleet.readings GROUP BY region",
    submitted_at: "2026-11-28T17:40:40Z",
    // Asha's console statement runs it: its `:cancel` stops the query.
    statement_id: "stmt_01jdf2qk7m9x4v8c3n5b6t0wz1",
  }),
  q({
    query_id: "q_7f3a91",
    state: "finished",
    statement_text: "-- Which devices reported late yesterday?\nSELECT d.device_id FROM samples.fleet.readings r",
    submitted_at: "2026-11-28T17:41:08Z",
    started_at: "2026-11-28T17:41:08Z",
    ended_at: "2026-11-28T17:41:09Z",
    wall_ns: 1420 * MS,
    rows_read: 24,
    bytes_scanned: 312 * 1024 * 1024,
  }),
  q({
    query_id: "q_fail1",
    state: "failed",
    statement_text: "SELECT * FROM main.ops.device_stats WHERE day = current_date()",
    submitted_at: "2026-11-28T17:38:51Z",
    started_at: "2026-11-28T17:38:51Z",
    ended_at: "2026-11-28T17:38:51Z",
    wall_ns: 100 * MS,
    rows_read: 0,
    bytes_scanned: 0,
    error_class: "TABLE_OR_VIEW_NOT_FOUND",
  }),
  q({
    query_id: "q_agent1",
    state: "finished",
    statement_text: "SELECT avg(battery_pct) FROM samples.fleet.readings",
    source: "agent",
    actor_kind: "agent",
    actor_name: "MCP",
    submitted_at: "2026-11-28T16:55:47Z",
    started_at: "2026-11-28T16:55:47Z",
    ended_at: "2026-11-28T16:55:48Z",
    wall_ns: 900 * MS,
    rows_read: 1,
    bytes_scanned: 96 * 1024 * 1024,
  }),
  q({
    query_id: "q_cx1",
    state: "cancelled",
    compute_id: "cmp-1",
    statement_text: "SELECT * FROM samples.orders_10gb.lineitem l JOIN samples.orders_10gb.orders o USING (orderkey)",
    submitted_at: "2026-11-28T15:02:11Z",
    started_at: "2026-11-28T15:02:11Z",
    ended_at: "2026-11-28T15:04:21Z",
    wall_ns: 130_000 * MS,
    bytes_scanned: 8.4 * 1024 * 1024 * 1024,
  }),
  q({
    query_id: "q_pr1",
    state: "failed",
    compute_id: "cmp-1",
    statement_text: "SELECT region, sum(temp_c) / count(DISTINCT device_id) FROM samples.fleet.readings",
    source: "bi_tool",
    actor_kind: "service",
    actor_name: "JDBC",
    principal_id: PRIYA,
    principal_name: "Priya Shah",
    submitted_at: "2026-11-28T14:44:19Z",
    started_at: "2026-11-28T14:44:19Z",
    ended_at: "2026-11-28T14:44:21Z",
    wall_ns: 2200 * MS,
    rows_read: 0,
    bytes_scanned: 410 * 1024 * 1024,
    error_class: "DIVIDE_BY_ZERO",
  }),
];

/**
 * What `GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries` answers for its parameters, as the API's list does: no `status` holds both phases,
 * live first; `from` bounds a live row's `submitted_at` and an ended row's `ended_at`; `page_size` rows a page (50
 * by default) and a `next_page_token` while more are left. No `person`: every query the stub's caller may see (own
 * and etl-m's, with Monitor there). `rows` replaces the stub's records.
 */
export function queryList(
  params: URLSearchParams,
  rows: readonly QueryRecord[] = QUERIES,
): { items: QueryRecord[]; next_page_token?: string } {
  const status = params.get("status");
  const from = params.get("from");
  const at = (r: QueryRecord) => Date.parse((r.phase === "live" ? r.submitted_at : r.ended_at) ?? "");
  const all = rows
    .filter(
      (r) =>
        (!params.get("person") || r.principal_id === params.get("person") || r.actor_id === params.get("person")) &&
        (!status || r.state === status) &&
        (!params.get("compute") || r.compute_id === params.get("compute")) &&
        (!params.get("source") || r.source === params.get("source")) &&
        (!params.get("reported_by") || r.reported_by === params.get("reported_by")) &&
        (!from || at(r) >= Date.parse(from)),
    )
    .sort((a, b) => Number(b.phase === "live") - Number(a.phase === "live"));
  const size = Number(params.get("page_size") ?? 50);
  const start = Number(params.get("page_token")?.slice(1) ?? 0);
  const items = all.slice(start, start + size);
  return start + size < all.length ? { items, next_page_token: `o${start + size}` } : { items };
}

/** The Query page's record of q_7f3a91 (`GET …/queries/q_7f3a91`, served shape). */
export const QUERY_RECORD: QueryRecord = {
  ...(QUERIES.find((r) => r.query_id === "q_7f3a91") as QueryRecord),
  statement_text:
    "-- Which devices reported late yesterday?\nSELECT d.device_id FROM samples.fleet.readings r JOIN samples.fleet.devices d USING (device_id)",
  compute_name: "default",
  cpu_ns: 9800 * MS,
  peak_memory_bytes: 412 * 1024 * 1024,
  spill_bytes: 0,
  statement_class: "query",
};

/** A returning person's Home: the newest is a query the list still knows, the last one is not. */
export const HOME: components["schemas"]["HomeBody"] = {
  workspace_id: WORKSPACE.id,
  recent: [
    { kind: "query", id: "stmt_01jdf2qk7m9x4v8c3n5b6t0wz1", state: "running", at: "2026-11-28T17:40:40Z" },
    { kind: "query", id: "stmt_2", state: "failed", at: "2026-11-28T17:38:51Z" },
    { kind: "query", id: "stmt_3", state: "succeeded", at: "2026-11-28T17:20:00Z" },
    { kind: "query", id: "stmt_4", state: "cancelled", at: "2026-11-28T17:10:00Z" },
  ],
  failed_runs: [],
  first_steps: {
    done: 1,
    total: 3,
    steps: [
      { step: "mcp_connected", at: "2026-11-20T09:00:00Z" },
      { step: "data_connected", at: null },
      { step: "first_query", at: null },
    ],
  },
  compute: { name: "default", state: "running", size: "XS", idle_timeout_seconds: 1800 },
};

export const CAPABILITIES_CREATE_COMPUTE = {
  ...CAPABILITIES,
  verbs: { ...CAPABILITIES.verbs, compute: ["CREATE"] },
};

/** The capabilities of a caller who may create a job: the Jobs page shows "New job". */
export const CAPABILITIES_CREATE_JOB = {
  ...CAPABILITIES,
  verbs: { ...CAPABILITIES.verbs, job: ["CREATE"] },
};

/** For `stubApi`: the caller may create a job, so the SQL page offers "Schedule". */
export const MAY_CREATE_JOB = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
};

/** An admin of the workspace: the right to create a budget is the one to change and to delete it. */
export const CAPABILITIES_BUDGETS = {
  ...CAPABILITIES,
  verbs: { ...CAPABILITIES.verbs, budget: ["CREATE"] },
  pages: [...CAPABILITIES.pages, "usage"],
};

const STEPS = ["installed", "organization", "mcp_connected", "data_connected", "first_query"] as const;

/** `GET /api/v1/w/{ws}/onboarding` with the first `done` steps done; all done by default, so Home stays Home. */
export const onboarding = (done: number = STEPS.length, extra: { dismissed?: boolean; sample?: string } = {}) => ({
  workspace_id: "ws_01jde6x3rgf8xsrbaebxn7q37a",
  steps: STEPS.map((step, i) => ({ step, done: i < done, at: i < done ? "2026-12-02T09:30:00Z" : null })),
  sample: { state: extra.sample ?? "absent", operation: null },
  dismissed: extra.dismissed ?? false,
});

/** Every request to the API, in order, for the tests that check what was sent. */
/** The notebook page (): a file id, its `.ipynb` with a Markdown, a SQL and a Python cell, the person's notebook
 * session, and the relay's read of it (the console's proposed envelope, `#lib/notebooks/calls.ts`). */
export const NB_FILE = "fil_01jf0nbdaily";
export const NOTEBOOK = {
  nbformat: 4,
  nbformat_minor: 5,
  metadata: { kernelspec: { name: "python3", display_name: "Python 3" } },
  cells: [
    { cell_type: "markdown", id: "intro", metadata: {}, source: "# Late devices" },
    {
      cell_type: "code",
      id: "q1",
      metadata: { krishiv: { language: "sql" } },
      source: "SELECT device_id FROM samples.fleet.devices",
      outputs: [],
      execution_count: null,
    },
    { cell_type: "code", id: "py1", metadata: {}, source: "df = spark.table('t')", outputs: [], execution_count: null },
  ],
};
export const NOTEBOOK_SESSION = {
  id: "nbs_1",
  file_id: NB_FILE,
  compute: "default",
  kernels: [],
  created_at: NOW,
};
export const relayNotebook = (token = "v1") => ({
  file_id: NB_FILE,
  volume: "me.files",
  volume_id: "vol_notebooks",
  path: "reports/late devices.ipynb",
  version_token: token,
  size: 900,
  notebook: NOTEBOOK,
});

/** The notebook's kept versions (catalog `list_file_versions`), newest first: the head, Bea's earlier save and a write
 * from outside the platform. Volume and path go as one segment each. */
export const NB_VERSIONS_PATH =
  "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_notebooks/files/reports%2Flate%20devices.ipynb/versions";
export const NB_VERSIONS = {
  versions: [
    {
      version: "s14",
      kind: "save",
      current: true,
      committed_at: "2026-11-28T17:30:00Z",
      size: 900,
      written_by: { kind: "person", id: "p-1", name: "Asha Rao" },
    },
    {
      version: "s9",
      kind: "save",
      current: false,
      committed_at: "2026-11-27T09:12:00Z",
      size: 640,
      written_by: { kind: "person", id: "usr_bea", name: "Bea Lindqvist" },
    },
    { version: "x7f2c", kind: "outside", current: false, committed_at: "2026-11-20T16:05:00Z", size: 512 },
  ],
};
/** Bea's earlier version `s9`, as the relay's `?version=` read gives it. */
export const NOTEBOOK_S9 = {
  ...NOTEBOOK,
  cells: [
    { cell_type: "markdown", id: "intro", metadata: {}, source: "# Late devices (draft)" },
    {
      cell_type: "code",
      id: "q1",
      metadata: { krishiv: { language: "sql" } },
      source: "SELECT * FROM samples.fleet.devices",
      outputs: [],
      execution_count: null,
    },
  ],
};

export type Sent = { method: string; path: string; request: Request };

export type Stubs = {
  sent: Sent[];
  /** The frame's reads have been answered (me, workspaces, version; in a workspace also its capabilities), and the
   * fonts loaded. */
  settled: () => Promise<void>;
  /** No API request has been open for 500 ms, no loading skeleton (`aria-busy`) is on the page, and the fonts
   * loaded. */
  idle: () => Promise<void>;
};

export type Answer = { status?: number; json?: unknown };
/**
 * Answers of their own, by `METHOD /path` (`GET /api/v1/me`); the status is 200 unless given; no `json`, no body (a 204).
 * A key with the request's query (`…/lookup?name=a`) goes before the one without.
 * A list answers one call each, in order; its last goes on answering. A `json` function answers for the call's parameters.
 */
export type Overrides = Record<string, Answer | Answer[]>;

/** Nobody has a role anywhere but in acme, the only workspace there is. */
export const ONE_WORKSPACE: Overrides = (() => {
  const only = <T extends { workspaces: { id: string }[] }>(x: T): T => ({
    ...x,
    workspaces: x.workspaces.filter((w) => w.id === WORKSPACE.id),
  });
  const people = PEOPLE.items.map(only);
  const teams = TEAMS.items.map(only);
  return {
    "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } },
    "GET /api/v1/org/people": { json: { items: people } },
    "GET /api/v1/org/teams": { json: { items: teams } },
    ...Object.fromEntries(people.map((p) => [`GET /api/v1/org/people/${p.id}`, { json: p }])),
    ...Object.fromEntries(teams.map((t) => [`GET /api/v1/org/teams/${t.id}`, { json: t }])),
  };
})();

/** The page's clock at NOW, its timers still running; call it before the page loads, then `nextPoll` to let the
 * console read again what it watches. */
export const runningClock = (page: Page) => page.clock.install({ time: new Date(NOW) });

/** Passes the half minute after which an open page reads what it watches again (`WATCH_POLL_MS`). */
export const nextPoll = (page: Page) => page.clock.fastForward(31_000);

/** A job's run as a job's list holds it (`recent_runs`), at 02:00 `i + 1` days before NOW. */
const recentRun = (job: string, i: number, state: string) => ({
  id: `run_${job}_${i}`,
  state,
  queued_at: `${new Date(Date.parse(NOW) - (i + 1) * 86_400_000).toISOString().slice(0, 10)}T02:00:00Z`,
});

/** The newest of them that ended and was not skipped, as a job's `last_ended_run` has it. */
const lastEnded = (runs: ReturnType<typeof recentRun>[]) => {
  const run = runs.find((r) => ["succeeded", "failed", "timed_out", "cancelled"].includes(r.state));
  return run ? { ...run, ended_at: run.queued_at } : null;
};

/** A principal as the server sends it; `name` is the console's proposal, not served yet. */
const ASHA_P = { kind: "person", id: "usr_asha", name: "Asha Rao" };
const PRIYA_P = { kind: "person", id: "usr_priya", name: "Priya Shah" };

/** A job as the server's `GET …/jobs` and `GET …/jobs/{job}` answer it; its runs ended in the order they were queued. */
export const job = (name: string, states: string[], extra: Record<string, unknown> = {}) => ({
  id: `job_${name}`,
  name,
  current_version: 3,
  definition: {
    tasks: [{ key: "load", kind: "sql", statements: ["SELECT 1"] }],
    triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "UTC" }],
  },
  paused: false,
  owner: ASHA_P,
  run_as: ASHA_P,
  managed_by: "console",
  created_at: "2026-11-01T10:00:00Z",
  updated_at: "2026-11-27T10:00:00Z",
  version: 7,
  recent_runs: states.map((s, i) => recentRun(name, i, s)),
  last_ended_run: lastEnded(states.map((s, i) => recentRun(name, i, s))),
  ...extra,
});

export const JOBS = {
  items: [
    job("daily_device_stats", ["failed", "failed", "succeeded"]),
    job("orders_rollup", ["succeeded", "failed"]),
    job("weekly_export", [], { paused: true, owner: PRIYA_P, run_as: PRIYA_P }),
  ],
};

/** The compute a definition names; without one it runs on automatic compute. */
const computeOf = (definition: object) => ("compute" in definition ? definition.compute : "auto");

/** `GET …/jobs?q=&owner=&failing=true&compute=` as the server answers it: the names that start so in any case, one
 * owner's jobs (`me`: Asha's), the jobs whose last run failed or timed out, and the jobs whose definition names exactly this compute. */
export const jobsFor = (params: URLSearchParams) => ({
  items: JOBS.items
    .filter((j) => j.name.toLowerCase().startsWith((params.get("q") ?? "").toLowerCase()))
    .filter((j) => params.get("failing") !== "true" || ["failed", "timed_out"].includes(j.last_ended_run?.state ?? ""))
    .filter(
      (j) => !params.get("owner") || j.owner.id === (params.get("owner") === "me" ? ASHA_P.id : params.get("owner")),
    )
    .filter((j) => !params.get("compute") || computeOf(j.definition) === params.get("compute")),
});

/** A coming fire as `GET …/jobs/fires` lists it. */
const jobFire = (name: string, fire_time: string, paused = false) => ({
  job_id: `job_${name}`,
  job_name: name,
  trigger_id: `trg_${name}`,
  time_zone: "UTC",
  overlap_policy: "skip",
  paused,
  dst: "none",
  fire_time,
  local_time: fire_time.replace("Z", "+00:00"),
});

/** `GET …/jobs/fires` from NOW: the unpaused jobs' next 02:00 UTC, one job's when `job=` asks. */
export const firesFor = (params: URLSearchParams) => {
  const items = [
    jobFire("daily_device_stats", "2026-11-29T02:00:00Z"),
    jobFire("orders_rollup", "2026-11-29T02:00:00Z"),
    jobFire("weekly_export", "2026-11-29T02:00:00Z", true),
  ].filter((f) => !params.get("job") || f.job_id === params.get("job"));
  return { from_used: NOW, items };
};

/** A run as `GET …/runs?job=` answers it. */
export const fullRun = (i: number, state: string, extra: Record<string, unknown> = {}) => ({
  id: `run_${i}`,
  job_id: "job_daily_device_stats",
  job_name: "daily_device_stats",
  job_version: 3,
  first_job_version: 3,
  parameters: {},
  state,
  trigger_kind: "cron",
  repair_pass: 0,
  queued_at: "2026-11-27T02:00:00Z",
  started_at: "2026-11-27T02:00:05Z",
  ended_at: "2026-11-27T02:04:07Z",
  ...extra,
});

/** `GET …/jobs/daily_device_stats`: two tasks and a cron trigger. */
export const DAILY = job("daily_device_stats", ["failed", "succeeded"], {
  definition: {
    tasks: [
      { key: "extract", kind: "sql", statements: ["SELECT 1", "SELECT 2"] },
      {
        key: "aggregate",
        kind: "python",
        file: "jobs/aggregate.py",
        after: ["extract"],
        retries: 1,
        timeout_seconds: 3600,
      },
    ],
    triggers: [{ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" }],
  },
});

/** Whether a cron field takes a number: a star, a number, a range, a list, or one of these with a step. */
const cronTakes = (field: string, n: number) =>
  field.split(",").some((part) => {
    const [range = "*", step] = part.split("/");
    const [from = 0, to = from] = range === "*" ? [0, 59] : range.split("-").map(Number);
    return n >= from && n <= to && (n - from) % Number(step ?? 1) === 0;
  });

/** `GET …/jobs/fires/preview`: the next five times of the asked schedule in the asked zone, after `NOW`. For zones
 * without a change of their clock in those days. */
export const firesPreviewFor = (params: URLSearchParams) => {
  const [minute = "*", hour = "*", day = "*", month = "*", weekday = "*"] = (params.get("expression") ?? "").split(" ");
  const zone = new Intl.DateTimeFormat("en", {
    timeZone: params.get("time_zone") ?? "UTC",
    timeZoneName: "longOffset",
  });
  const offset =
    zone
      .formatToParts(new Date(NOW))
      .find((p) => p.type === "timeZoneName")
      ?.value.slice(3) || "+00:00";
  const ahead = Date.parse(`2026-01-01T00:00:00Z`) - Date.parse(`2026-01-01T00:00:00${offset}`);
  const items = [];
  const start = Math.floor(Date.parse(NOW) / 60_000) + 1;
  for (let at = start; items.length < 5 && at < start + 366 * 24 * 60; at++) {
    const local = new Date(at * 60_000 + ahead);
    const fits =
      cronTakes(minute, local.getUTCMinutes()) &&
      cronTakes(hour, local.getUTCHours()) &&
      cronTakes(day, local.getUTCDate()) &&
      cronTakes(month, local.getUTCMonth() + 1) &&
      cronTakes(weekday, local.getUTCDay());
    if (!fits) continue;
    const fire_time = new Date(at * 60_000).toISOString().replace(".000Z", "Z");
    items.push({ fire_time, local_time: local.toISOString().slice(0, 19) + offset, dst: "none" });
  }
  return { items };
};

/** `GET …/runs/run_212`: the failed run of `JOB_RUNS`. */
export const RUN_212 = fullRun(212, "failed");

/** `GET …/runs/run_212/tasks`: extract failed twice (the second with an error class and two queries), aggregate
 * never ran because of it. */
export const RUN_212_TASKS = {
  items: [
    {
      id: "att_1",
      task_key: "extract",
      task_kind: "sql",
      repair_pass: 0,
      attempt: 1,
      state: "failed",
      query_ids: ["q_7f3a91"],
      error_class: "TABLE_OR_VIEW_NOT_FOUND",
      started_at: "2026-11-27T02:00:05Z",
      ended_at: "2026-11-27T02:01:05Z",
    },
    {
      id: "att_2",
      task_key: "extract",
      task_kind: "sql",
      repair_pass: 0,
      attempt: 2,
      state: "failed",
      query_ids: ["q_8a01", "q_8a02"],
      error_class: "DIVIDE_BY_ZERO",
      started_at: "2026-11-27T02:02:05Z",
      ended_at: "2026-11-27T02:04:05Z",
    },
    {
      id: "att_3",
      task_key: "aggregate",
      task_kind: "python",
      repair_pass: 0,
      attempt: 1,
      state: "upstream_failed",
      query_ids: [],
      error_class: null,
      started_at: null,
      ended_at: "2026-11-27T02:04:06Z",
    },
  ],
};

/** `GET …/runs/run_211/tasks`: both tasks ran at the first attempt, one after the other. */
export const RUN_211_TASKS = {
  items: ["extract", "aggregate"].map((task_key, i) => ({
    ...RUN_212_TASKS.items[1],
    id: `att_211_${i}`,
    task_key,
    attempt: 1,
    state: "succeeded",
    query_ids: [],
    error_class: null,
    started_at: `2026-11-27T02:0${2 * i}:05Z`,
    ended_at: `2026-11-27T02:0${2 * i + 2}:05Z`,
  })),
};

/** `GET …/runs/run_212/logs?task=extract`: what each attempt wrote. */
export const logFor = (params: URLSearchParams) => {
  const attempt = Number(params.get("attempt") ?? 2);
  const after = Number(params.get("after") ?? 0);
  const line = (n: number, more: object) => ({
    offset: n * 100,
    line: JSON.stringify({ time: `2026-11-27T02:0${attempt}:0${n}Z`, source: "statement", level: "info", ...more }),
  });
  const last =
    attempt === 1
      ? { message: "The table main.ops.readings does not exist.", error_class: "TABLE_OR_VIEW_NOT_FOUND" }
      : { message: "Division by zero in amount / units.", error_class: "DIVIDE_BY_ZERO" };
  const [first, second] = attempt === 1 ? ["q_7f3a90", "q_7f3a91"] : ["q_8a01", "q_8a02"];
  const items = [
    line(1, { message: "the statement starts", statement: 1, sql: "SELECT 1", query_id: first }),
    line(2, { message: "the statement finished", statement: 1, query_id: first }),
    line(3, { message: "the statement starts", statement: 2, sql: "SELECT 2", query_id: second }),
    // As the server closes a log: the error names no statement.
    line(4, { ...last, level: "error" }),
  ].filter((l) => l.offset > after);
  return { items, next_after: 400, repair_pass: 0, attempt, ended: true };
};

export const JOB_RUNS = {
  items: [fullRun(212, "failed"), fullRun(211, "succeeded", { trigger_kind: "manual" })],
};

const COMPARED = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const compared = (task_key: string, seconds: number, extra: Record<string, unknown> = {}) => ({
  id: `att_${task_key}`,
  task_key,
  task_kind: "sql",
  repair_pass: 0,
  attempt: 1,
  state: "succeeded",
  query_ids: [],
  error_class: null,
  started_at: "2026-11-27T02:01:00Z",
  ended_at: new Date(Date.UTC(2026, 10, 27, 2, 1, seconds)).toISOString().replace(".000Z", "Z"),
  ...extra,
});
const AGGREGATE = compared("aggregate", 20, { task_kind: "python" });
const version = (number: number, average: string) => ({
  id: `jv_${number}`,
  number,
  source: "ui",
  created_by: "usr_ada",
  created_at: "2026-11-26T09:00:00Z",
  definition: {
    tasks: [
      { key: "prepare", kind: "sql", statements: ["SELECT 1"] },
      {
        key: "extract",
        kind: "sql",
        after: ["prepare"],
        statements: [`SELECT region,\n  ${average} AS avg_temp\nFROM main.ops.readings_daily`],
      },
      { key: "aggregate", kind: "python", file: "jobs/aggregate.py", after: ["extract"] },
    ],
  },
});
/** Compare runs, 211 with 212: version 3 divides by zero in `extract`, so `aggregate` has no attempt in 212. */
export const COMPARE_PAGE = {
  [`GET ${COMPARED}/runs/run_211`]: {
    json: fullRun(211, "succeeded", { job_version: 2, trigger_kind: "manual", parameters: { day: "2026-11-26" } }),
  },
  [`GET ${COMPARED}/runs/run_212`]: { json: fullRun(212, "failed", { parameters: { day: "2026-11-27" } }) },
  [`GET ${COMPARED}/runs/run_211/tasks`]: {
    json: { items: [compared("prepare", 42), compared("extract", 40), AGGREGATE] },
  },
  [`GET ${COMPARED}/runs/run_212/tasks`]: {
    json: {
      items: [
        compared("prepare", 43),
        compared("extract", 41, { attempt: 2, state: "failed", error_class: "DIVIDE_BY_ZERO" }),
      ],
    },
  },
  [`GET ${COMPARED}/jobs/job_daily_device_stats/versions`]: {
    json: { items: [version(3, "sum(temp_c) / count(*)"), version(2, "try_divide(sum(temp_c), count(*))")] },
  },
} satisfies Overrides;

const FRAME_READS = ["/api/v1/me", "/api/v1/org/workspaces"];
/** The Admin area's frame also reads the organization, for its name. With one workspace the header names none, so
 * it may never ask. */
const ADMIN_READ = "/api/v1/org";
/** A workspace page's frame also reads the capabilities and the compute picker's list (`?usable=1`). */
const WORKSPACE_READS = ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities"];

/** Follows a link inside the open page, as a link on the page would: the router moves, the page is not reloaded. */
export async function followLink(page: Page, href: string): Promise<void> {
  await page.evaluate((to) => {
    const link = document.createElement("a");
    link.href = to;
    document.querySelector(".k-main")!.append(link);
    link.click();
    link.remove();
  }, href);
  const [path, query] = href.split("?");
  await page.waitForURL((url) => url.pathname === path && (query === undefined || url.search === `?${query}`));
}

/** Stubs the signed-in API; `overrides` answers a path (`GET /api/v1/me`) with its own status and body. */
export async function stubApi(page: Page, overrides: Overrides = {}): Promise<Stubs> {
  const sent: Sent[] = [];
  let open = 0;
  let quietSince = Date.now();
  const answered = new Set<string>();
  const listed = overrides["GET /api/v1/org/workspaces"] ?? overrides["/api/v1/org/workspaces"];
  const listedJson = (Array.isArray(listed) ? listed[0] : listed)?.json as { items?: unknown[] } | undefined;
  const oneWorkspace = listedJson?.items?.length === 1;
  const waiters: (() => void)[] = [];
  const decisions: Decisions = new Map();
  /** How many calls each override has answered. Set before the routes: a page already open can call at once. */
  const overrideCalls = new Map<string, number>();
  const onWorkspacePage = () => new URL(page.url()).pathname.startsWith("/w/acme");
  const onAdminPage = () => /^\/org(\/|$)/.test(new URL(page.url()).pathname);
  const ready = () =>
    FRAME_READS.every((p) => answered.has(p)) &&
    (!onWorkspacePage() || WORKSPACE_READS.every((p) => answered.has(p))) &&
    (!onAdminPage() || oneWorkspace || answered.has(ADMIN_READ));
  const answer = (url: URL) => {
    answered.add(url.pathname);
    if (ready()) for (const w of waiters.splice(0)) w();
  };

  await page.route("**/api/v1/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const method = request.method();
    sent.push({ method, path: url.pathname, request });
    open++;
    try {
      await reply(route, method, url);
    } finally {
      open--;
      quietSince = Date.now();
    }
  });

  // The notebook relay (data plane, never `/api/`): the notebook's read and the caller's stored outputs (none); a
  // page test answers saves and kernels itself.
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
    (route) =>
      route.fulfill({
        json: new URL(route.request().url()).searchParams.has("version")
          ? { ...relayNotebook("s9"), size: 640, notebook: NOTEBOOK_S9, read_only: true }
          : relayNotebook(),
      }),
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}/outputs`,
    (route) => route.fulfill({ json: route.request().method() === "PUT" ? { object_version: "o1" } : { cells: [] } }),
  );

  async function reply(route: Route, method: string, url: URL) {
    const path = `${method} ${url.pathname}`;
    const asked = `${path}${url.search}`;
    const key = asked in overrides ? asked : path;
    const own = overrides[key];
    const nth = overrideCalls.get(key) ?? 0;
    const override = Array.isArray(own) ? own[Math.min(nth, own.length - 1)] : own;
    if (override) {
      overrideCalls.set(key, nth + 1);
      await (override.json === undefined
        ? route.fulfill({ status: override.status ?? 200 })
        : route.fulfill({
            status: override.status ?? 200,
            json: typeof override.json === "function" ? override.json(url.searchParams) : override.json,
          }));
      answer(url);
      return;
    }
    if (method === "DELETE" && /^\/api\/v1\/me\/(tokens|credentials|sessions)\/[^/]+$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    // A password change: a current password starting with `wrong` is `400 wrong_password`, any other a 204.
    if (method === "PUT" && url.pathname === "/api/v1/org/system/backup-schedule") {
      const set = route.request().postDataJSON() as object;
      await route.fulfill({ json: { ...BACKUP_SCHEDULE, ...set, version: BACKUP_SCHEDULE.version + 1 } });
      answer(url);
      return;
    }
    if (method === "POST" && url.pathname === "/api/v1/org/system/backups") {
      await route.fulfill({ status: 202, json: BACKUP_ASKED });
      answer(url);
      return;
    }
    if (method === "POST" && url.pathname === "/api/v1/me/credentials/password:change") {
      const { current } = route.request().postDataJSON() as { current: string };
      await (current.startsWith("wrong")
        ? route.fulfill({
            status: 400,
            json: { error: { code: "wrong_password", message: "wrong password", support_id: "stub-400" } },
          })
        : route.fulfill({ status: 204 }));
      answer(url);
      return;
    }
    if (method === "POST" && /^\/api\/v1\/org\/people\/[^/]+\/sessions:revoke-all$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    // A team: deleting it or a member is a 204; a name another team has (any case), or a person already in it, a 409.
    if (method === "DELETE" && /^\/api\/v1\/org\/teams\/[^/]+(\/members\/[^/]+)?$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (method === "DELETE" && (isAgentDelete(url.pathname) || isFlagDelete(url.pathname))) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    // A service principal, its tokens and its trust rules: a delete is a 204; a name another has (any case) is a 409.
    if (
      method === "DELETE" &&
      /^\/api\/v1\/org\/service-principals\/[^/]+(\/(tokens|trust-rules)\/[^/]+)?$/.test(url.pathname)
    ) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (method === "DELETE" && /^\/api\/v1\/w\/[^/]+\/notebook-presence\/[^/]+$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (method === "DELETE" && /^\/api\/v1\/w\/[^/]+\/budgets\/[^/]+$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (method === "DELETE" && /^\/api\/v1\/org\/oidc-providers\/[^/]+$/.test(url.pathname)) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (
      method === "DELETE" &&
      /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/(members\/[^/]+|grants)$/.test(url.pathname)
    ) {
      await route.fulfill({ status: 204 });
      answer(url);
      return;
    }
    if (
      teamConflict(method, url.pathname, route.request()) ||
      servicePrincipalConflict(method, url.pathname, route.request())
    ) {
      await route.fulfill({
        status: 409,
        json: { error: { code: "conflict", message: "already exists", support_id: "stub-409" } },
      });
      answer(url);
      return;
    }
    // An address already in the organization (any that starts with `taken`) is refused alone.
    if (method === "POST" && url.pathname === "/api/v1/org/people") {
      const sent = route.request().postDataJSON() as { email: string };
      if (sent.email.startsWith("taken")) {
        await route.fulfill({
          status: 409,
          json: { error: { code: "conflict", message: "that address is already a person", support_id: "stub-409" } },
        });
        answer(url);
        return;
      }
    }
    const json = answerFor(method, url, route.request(), decisions);
    if (json === undefined) {
      await route.fulfill({
        status: 404,
        json: { error: { code: "KRISHIV_NOT_FOUND", message: "not found", support_id: "stub-404" } },
      });
    } else {
      await route.fulfill({ status: method === "POST" && isAgentMade(url.pathname) ? 201 : 200, json });
    }
    answer(url);
  }

  const fonts = () => page.evaluate(() => document.fonts.ready.then(() => undefined));
  return {
    sent,
    settled: () =>
      new Promise<void>((resolve) => {
        if (ready()) resolve();
        else waiters.push(resolve);
      }).then(fonts),
    idle: async () => {
      // A panel that mounts once an earlier answer renders asks only then: under load that render can outlast the
      // quiet window, so a loading skeleton still on the page means the page is not idle yet.
      await expect
        .poll(
          async () =>
            open === 0 && Date.now() - quietSince >= 500 && (await page.locator('[aria-busy="true"]').count()) === 0,
          { intervals: [100] },
        )
        .toBe(true);
      await fonts();
    },
  };
}

/** A name another service principal has, in any case. */
function servicePrincipalConflict(method: string, path: string, request: Request): boolean {
  const match = /^\/api\/v1\/org\/service-principals(?:\/([^/:]+))?$/.exec(path);
  if (!match || (method !== "POST" && method !== "PATCH")) return false;
  const name = (request.postDataJSON() as { name: string }).name.toLowerCase();
  return SERVICE_PRINCIPALS.items.some((s) => s.id !== match[1] && s.name.toLowerCase() === name);
}

function answerFor(method: string, url: URL, request: Request, decisions: Decisions): unknown {
  const path = url.pathname;
  if (method === "GET") {
    switch (path) {
      case "/api/v1/me":
        return ME;
      case "/api/v1/org":
        return ORGANIZATION;
      case "/api/v1/org/overview":
        return OVERVIEW;
      case "/api/v1/org/quotas":
        return QUOTAS;
      case "/api/v1/org/workspaces":
        return WORKSPACES;
      case "/api/v1/version":
        return VERSION;
      case "/api/v1/auth/methods":
        return AUTH_METHODS;
      case "/api/v1/auth/setup/c0de":
        return setupLink();
      case "/api/v1/auth/invitations/c0de":
        return INVITATION;
      case "/api/v1/me/client-consent":
        return CLIENT_CONSENT;
      case "/api/v1/me/device-requests/WDJB-MJHT":
        return deviceRequest();
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities":
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/me/capabilities":
        return CAPABILITIES;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding":
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/onboarding":
        return onboarding();
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/saved-queries":
        return { items: [] };
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes":
        return COMPUTES;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-sizes":
        return SIZES;
      case "/api/v1/me/tokens":
        return TOKENS;
      case "/api/v1/me/credentials":
        return CREDENTIALS;
      case "/api/v1/me/sessions":
        return MY_SESSIONS;
      case "/api/v1/org/system/health":
        return SYSTEM_HEALTH;
      case "/api/v1/org/system/backup-schedule":
        return BACKUP_SCHEDULE;
      case "/api/v1/org/system/backups":
        return { items: BACKUPS };
      case "/api/v1/org/people":
        return PEOPLE;
      case "/api/v1/org/teams":
        return TEAMS;
      case "/api/v1/org/service-principals":
        return SERVICE_PRINCIPALS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/secrets":
        return SECRETS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/certifications":
        return { items: [] };
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags":
        return TAGS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags/tag_level":
        return TAGS.items[0];
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags/tag_level/assignments":
        return TAGGED;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tags/tag_level/policies":
        return TAG_POLICIES;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-policies":
        return COMPUTE_POLICIES;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/compute-policies/compliance":
        return COMPUTE_BREAKS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/webhooks":
        return WEBHOOKS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs":
        return CATALOGS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_order":
        return OBJECT_ORDER;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/health":
        return HEALTH;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/failure-causes":
        return FAILURE_CAUSES;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/home":
        return HOME;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/alert-events":
        return { items: [] };
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries":
        return queryList(url.searchParams);
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_wait1":
        return QUERIES.find((r) => r.query_id === "q_wait1");
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91":
        return QUERY_RECORD;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs":
        return jobsFor(url.searchParams);
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires":
        return firesFor(url.searchParams);
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/daily_device_stats":
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats":
        return DAILY;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats/backfills":
        return { items: [] };
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs":
        // `job=` takes an id alone, as the server does: a name is answered with a 400 (here: nothing to serve).
        if (!(url.searchParams.get("job") ?? "job_").startsWith("job_")) return undefined;
        return { items: JOB_RUNS.items.filter((r) => r.state === (url.searchParams.get("state") ?? r.state)) };
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview":
        return firesPreviewFor(url.searchParams);
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_212":
        return RUN_212;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_212/tasks":
        return RUN_212_TASKS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_212/logs":
        return logFor(url.searchParams);
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/runs/run_211/tasks":
        return RUN_211_TASKS;
      case "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/job_daily_device_stats/versions":
        return {
          items: [
            {
              id: "jv_3",
              number: 3,
              source: "ui",
              definition: DAILY.definition,
              created_at: "2026-11-27T10:00:00Z",
              created_by: ASHA,
            },
          ],
        };
    }
    const project = projectAnswer(path, url.searchParams);
    if (project) return project;
    const pipeline = pipelineAnswer(path, url.searchParams);
    if (pipeline) return pipeline;
    const audit = auditAnswer(path, url.searchParams);
    if (audit) return audit;
    // Any other query by the engine's id, as the list holds it (Run again reads the text there).
    const record = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/queries\/([^/:]+)$/.exec(path);
    const found = record && QUERIES.find((r) => r.query_id === decodeURIComponent(record[1] ?? ""));
    if (found) return found;
    const schemas = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/catalogs\/([^/]+)\/schemas$/.exec(path);
    if (schemas) return SCHEMAS[schemas[1] ?? ""];
    const objects = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/schemas\/([^/]+)\/objects$/.exec(path);
    if (objects) return OBJECTS[objects[1] ?? ""];
    const catalog = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/catalogs\/([^/:]+)$/.exec(path);
    if (catalog && CATALOG_BY_ID[catalog[1] ?? ""]) return CATALOG_BY_ID[catalog[1] ?? ""];
    const schema = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/schemas\/([^/:]+)$/.exec(path);
    if (schema && SCHEMA_BY_ID[schema[1] ?? ""]) return SCHEMA_BY_ID[schema[1] ?? ""];
    const one = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/computes\/([^/:]+)(\/[a-z]+)?$/.exec(path);
    const compute = one && COMPUTES.items.find((c) => c.name === one[1]);
    if (compute) {
      switch (one[2]) {
        case undefined:
          return compute;
        case "/sessions":
          return SESSIONS;
        case "/events":
          return compute.state === "stopped" ? STOPPED_EVENTS : EVENTS;
        case "/workload":
          return WORKLOAD;
        case "/capabilities":
          return {
            views: { sessions: { available: true }, workload: { available: true } },
          };
      }
    }
  }
  if (
    method === "POST" &&
    /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/computes\/[^/]+(:start|:stop|:resize|\/sessions\/[^/]+:close)$/.test(
      path,
    )
  )
    return { id: "op-1", kind: "compute.start", state: "pending", created_at: NOW, finished_at: null };
  if (method === "POST" && path === "/api/v1/me/tokens")
    return {
      token: {
        ...TOKENS.items[1],
        id: "tok_01jde6x3rgf8xsrbaebxn7q34d",
        name: "superset-prod",
        last_used_at: undefined,
      },
      secret: "kpat_org_example_example_example",
    };
  if (method === "POST" && path === "/api/v1/org/people") return addedPerson(request.postDataJSON());
  const reinvite = /^\/api\/v1\/org\/people\/([^/:]+):reinvite$/.exec(path);
  const invited = reinvite && PEOPLE.items.find((p) => p.id === reinvite[1]);
  if (invited)
    return {
      ...addedPerson(invited).invitation,
      code: "inv-again",
      url: "https://console.example.com/invite/inv-again",
    };
  const change = /^\/api\/v1\/org\/people\/([^/:]+):(deactivate|reactivate)$/.exec(path);
  const changed = change && PEOPLE.items.find((p) => p.id === change[1]);
  if (changed)
    return {
      ...changed,
      state: change[2] === "deactivate" ? "deactivated" : "active",
      version: changed.version + 1,
    };
  const one = /^\/api\/v1\/org\/people\/([^/:]+)(\/owned|:reset-credentials|:reset-second-step)?$/.exec(path);
  const person = one && PEOPLE.items.find((p) => p.id === one[1]);
  if (person && method === "GET" && one[2] === undefined) return person;
  if (person && method === "GET" && one[2] === "/owned") return person.name === "Priya Shah" ? OWNED : { items: [] };
  if (person && method === "PATCH" && one[2] === undefined)
    return { ...person, ...request.postDataJSON(), version: person.version + 1 };
  if (person && method === "POST" && (one[2] === ":reset-credentials" || one[2] === ":reset-second-step"))
    return RESET_CODE;
  if (method === "POST" && path === "/api/v1/org/teams") {
    const sent = request.postDataJSON() as { name: string };
    return {
      id: "team_01jde6x3rgf8xsrbaebxn7q36z",
      name: sent.name,
      member_count: 0,
      workspaces: [],
      version: 1,
      created_at: NOW,
    };
  }
  const flag = flagAnswer(method, path, request);
  if (flag) return flag;
  const agent = agentAnswer(method, path, request);
  if (agent) return agent;
  const proposal = proposalAnswer(method, path, decisions);
  if (proposal) return proposal;
  if (method === "POST" && path === "/api/v1/org/service-principals")
    return {
      id: "sp_01jde6x3rgf8xsrbaebxn7q3az",
      name: (request.postDataJSON() as { name: string }).name,
      deactivated: false,
      version: 1,
      created_at: NOW,
    };
  const spState = /^\/api\/v1\/org\/service-principals\/([^/:]+):(deactivate|reactivate)$/.exec(path);
  const spChanged = spState && SERVICE_PRINCIPALS.items.find((x) => x.id === spState[1]);
  if (spChanged && method === "POST")
    return { ...spChanged, deactivated: spState[2] === "deactivate", version: spChanged.version + 1 };
  const spPath = /^\/api\/v1\/org\/service-principals\/([^/]+)(\/tokens|\/trust-rules)?$/.exec(path);
  const sp = spPath && SERVICE_PRINCIPALS.items.find((x) => x.id === spPath[1]);
  if (sp && spPath[2] === undefined && method === "GET") return sp;
  if (sp && spPath[2] === undefined && method === "PATCH")
    return { ...sp, ...request.postDataJSON(), version: sp.version + 1 };
  if (sp && spPath[2] === "/tokens" && method === "GET")
    return sp.name === "ci-deploy" ? SERVICE_TOKENS : { items: [] };
  // Also for an account that was just made, which is not in the list.
  if (spPath?.[2] === "/tokens" && method === "POST")
    return {
      token: {
        ...SERVICE_TOKENS.items[1],
        id: "tok_01jde6x3rgf8xsrbaebxn7q3bz",
        name: (request.postDataJSON() as { name: string }).name,
      },
      // Not shaped like a real token: the secret scan reads test files too.
      secret: "ksat_example_example_example",
    };
  if (sp && spPath[2] === "/trust-rules" && method === "GET")
    return sp.name === "ci-deploy" ? TRUST_RULES : { items: [] };
  if (sp && spPath[2] === "/trust-rules" && method === "POST") {
    const sent = request.postDataJSON() as { claims?: Record<string, string> };
    const rule = {
      ...TRUST_RULES.items[0],
      issuer: "https://token.actions.githubusercontent.com",
      scope: "read",
      workspaces: [],
      token_minutes: 15,
      ...sent,
      id: "trl_01jde6x3rgf8xsrbaebxn7q3cz",
      last_used_at: undefined,
    };
    return sent.claims?.environment
      ? { rule, warning: "Give the environment deployment branch rules in GitHub: the platform cannot see them." }
      : { rule };
  }
  const teamPath = /^\/api\/v1\/org\/teams\/([^/]+)(\/members)?$/.exec(path);
  const team = teamPath && TEAMS.items.find((t) => t.id === teamPath[1]);
  if (team && teamPath[2] === undefined && method === "GET") return team;
  if (team && teamPath[2] === undefined && method === "PATCH")
    return { ...team, ...request.postDataJSON(), version: team.version + 1 };
  if (team && teamPath[2] === "/members" && method === "GET") return TEAM_MEMBERS[team.id] ?? { items: [] };
  if (team && teamPath[2] === "/members" && method === "POST") {
    const p = PEOPLE.items.find((x) => x.id === (request.postDataJSON() as { principal: string }).principal);
    return p ? teamMember(p, NOW) : undefined;
  }
  if (path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/members") {
    if (method === "GET") {
      // As the server: `q` is the start of a name or address, `kind` one kind.
      const q = (url.searchParams.get("q") ?? "").toLowerCase();
      const kind = url.searchParams.get("kind");
      const starts = (x: object, key: string) =>
        String((x as Record<string, unknown>)[key] ?? "")
          .toLowerCase()
          .startsWith(q);
      return {
        items: WS_MEMBERS.items.filter(
          (x) => (kind === null || x.principal.kind === kind) && (starts(x, "name") || starts(x, "email")),
        ),
      };
    }
    const sent = (request.postDataJSON() as { principal: string }).principal;
    const p = PEOPLE.items.find((x) => x.id === sent);
    const t = TEAMS.items.find((x) => x.id === sent);
    if (p) return teamMember(p, NOW);
    if (sent === NIGHTLY.id) return { id: sent, principal: { ...NIGHTLY }, name: NIGHTLY.name, added_at: NOW };
    if (sent === "sp_01jde6x3rgf8xsrbaebxn7q3az")
      return {
        id: sent,
        principal: { id: sent, kind: "service_principal", name: "finance" },
        name: "finance",
        added_at: NOW,
      };
    return t && { id: t.id, principal: { id: t.id, kind: "team", name: t.name }, name: t.name, added_at: NOW };
  }
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/principals") return found(url.searchParams);
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/role-bindings") return WS_ROLES;
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/role-bindings") return { items: [] };
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37c/members") return { items: [] };
  const binding = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/role-bindings\/([^/]+)$/.exec(path);
  if (method === "PUT" && binding) {
    const { roles } = request.postDataJSON() as { roles: string[] };
    return { id: binding[1], principal: { id: binding[1], kind: "person" }, name: "", roles };
  }
  if (method === "GET" && path === WORKSPACE_MAINTENANCE_PATH) return WORKSPACE_MAINTENANCE;
  if (path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/settings/agents") {
    if (method === "GET") return AGENT_SETTINGS;
    if (method === "PUT") return { ...(request.postDataJSON() as object), version: AGENT_SETTINGS.version + 1 };
  }
  const setting = SETTINGS[/^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/settings\/([^/]+)$/.exec(path)?.[1] ?? ""];
  if (setting && method === "GET") return setting;
  if (setting && method === "PUT")
    return { ...setting, value: (request.postDataJSON() as { value: unknown }).value, version: setting.version + 1 };
  const orgSetting = ORG_SETTINGS[/^\/api\/v1\/org\/settings\/([^/]+)$/.exec(path)?.[1] ?? ""];
  if (orgSetting && method === "GET") return orgSetting;
  if (orgSetting && method === "PUT")
    return {
      ...orgSetting,
      value: (request.postDataJSON() as { value: unknown }).value,
      version: orgSetting.version + 1,
    };
  if (path === "/api/v1/org/oidc-providers")
    return method === "GET"
      ? PROVIDERS
      : { ...request.postDataJSON(), id: "idp_01jde6x3rgf8xsrbaebxn7q36z", enabled: false, version: 1 };
  const providerPath = /^\/api\/v1\/org\/oidc-providers\/([^/:]+)(:test)?$/.exec(path);
  const provider = providerPath && PROVIDERS.items.find((p) => p.id === providerPath[1]);
  if (provider && method === "PATCH") return { ...provider, ...request.postDataJSON(), version: provider.version + 1 };
  if (provider && method === "POST" && providerPath[2])
    return {
      checks: [
        { check: "discovery", outcome: "ok" },
        { check: "key_set", outcome: provider.enabled ? "ok" : "unreachable" },
      ],
    };
  if (path === "/api/v1/org/quotas" && method === "PUT")
    return { ...request.postDataJSON(), version: QUOTAS.version + 1 };
  if (path === "/api/v1/org" && method === "PATCH")
    return { ...ORGANIZATION, ...request.postDataJSON(), version: ORGANIZATION.version + 1 };
  if (path === "/api/v1/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a" && method === "GET") return WORKSPACE;
  if (path === "/api/v1/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a" && method === "PATCH")
    return { ...WORKSPACE, ...request.postDataJSON(), version: WORKSPACE.version + 1 };
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/shared") return { items: [] };
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/result-shares")
    return { items: [], sharing_enabled: true };
  // The page "People" asks every workspace the person is in.
  if (method === "GET" && /^\/api\/v1\/w\/ws_\w+\/access-requests$/.test(path)) return { items: [] };
  // By name for the one table the Access page asks about, and by id for any page of the catalog (its owner's name).
  if (path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants")
    return method === "POST" ||
      /^(table\/main\.ops\.readings|compute\/cmp-\d|(catalog|schema|table|view|metric_view|function|volume|secret)\/[a-z]+_\w+)$/.test(
        url.searchParams.get("object") ?? "",
      )
      ? GRANTS
      : undefined;
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage")
    return url.searchParams.get("group_by") === "person"
      ? USAGE
      : url.searchParams.get("group_by") === "day"
        ? USAGE_DAYS
        : { ...USAGE, group_by: [url.searchParams.get("group_by")], groups: [{ ...USAGE.totals, kind: "none" }] };
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage/forecast") return FORECAST;
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/usage/size-advice") return SIZE_ADVICE;
  if (method === "GET" && path === "/api/v1/org/cost-tags") return COST_TAGS;
  const budgetPath = /^\/api\/v1\/w\/ws_01jde6x3rgf8xsrbaebxn7q37a\/budgets(?:\/([^/]+)(\/status)?)?$/.exec(path);
  if (budgetPath) {
    const found = BUDGETS.items.find((b) => b.id === budgetPath[1]);
    if (!budgetPath[1]) return method === "POST" ? budget("bud_made", "", {}, request.postDataJSON()) : BUDGETS;
    if (budgetPath[2]) return BUDGET_STATUS.find((b) => b.budget_id === budgetPath[1]);
    if (!found || method !== "PATCH") return found;
    return { ...found, ...request.postDataJSON(), version: found.version + 1 };
  }
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections") return { items: [] };
  const connector = connectorAnswer(method, path);
  if (connector) return connector;
  if (method === "GET" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/branches" && !url.searchParams.has("table"))
    return { items: [] };
  if (method === "POST" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain")
    return explained(request.postDataJSON());
  if (method === "PATCH" && path === "/api/v1/me") return { ...ME, ...request.postDataJSON(), version: 2 };
  if (method === "POST" && path === "/api/v1/me/credentials/totp:begin")
    return {
      challenge_id: "ch-totp",
      secret: "JBSWY3DPEHPK3PXP",
      uri: "otpauth://totp/krishiv:asha?secret=JBSWY3DPEHPK3PXP",
    };
  if (method === "POST" && path === "/api/v1/me/credentials/totp:finish")
    return { credential: { id: "cred_01jde6x3rgf8xsrbaebxn7q34f", kind: "totp", created_at: NOW }, recovery_codes: [] };

  // The notebook page: an `edit` (or `read`) ticket, and the person's notebook session.
  if (method === "POST" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-tickets") {
    const r = (request.postDataJSON() as { right: string }).right;
    return { ticket: `nbt-${r}`, right: r, generation: 3, expires_at: "2026-12-13T18:00:00Z" };
  }
  if (method === "POST" && path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/notebook-sessions")
    return NOTEBOOK_SESSION;
  if (method === "GET" && path === NB_VERSIONS_PATH) return NB_VERSIONS;
  if (method === "POST" && (path === "/api/v1/auth/sign-out" || path === "/api/v1/me/sessions:revoke-all")) return {};
  return undefined;
}

/** A team POST or rename the server refuses with 409: a name another team has (by its folded form), or a person
 * already a member. */
function teamConflict(method: string, path: string, request: Request): boolean {
  const named =
    (method === "POST" && path === "/api/v1/org/teams") ||
    (method === "PATCH" && /^\/api\/v1\/org\/teams\/[^/]+$/.test(path));
  if (named) {
    const name = (request.postDataJSON() as { name: string }).name.toLocaleLowerCase();
    const self = path.split("/")[5];
    return TEAMS.items.some((t) => t.name.toLocaleLowerCase() === name && t.id !== self);
  }
  const members = /^\/api\/v1\/org\/teams\/([^/]+)\/members$/.exec(path);
  if (method === "POST" && members) {
    const principal = (request.postDataJSON() as { principal: string }).principal;
    return (TEAM_MEMBERS[members[1] ?? ""]?.items ?? []).some((mb) => mb.id === principal);
  }
  return false;
}

/** An external Postgres, registered as the catalog `crm`. */
export const FOREIGN = {
  id: "cat_crm",
  name: "crm",
  kind: "foreign",
  owner: "usr_asha",
  comment: null,
  created_at: NOW,
  version: 1,
  connection: "con_crm",
};

export const CRM = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
    json: { items: [{ id: "cat_crm", kind: "catalog", full_name: "crm" }] },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_crm": { json: FOREIGN },
  // As the server lists them: the id of a schema or a table is its name.
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_crm/schemas": {
    json: {
      items: [
        { id: "public", name: "public" },
        { id: "sales", name: "sales" },
      ],
    },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/catalogs/cat_crm/schemas/sales/tables": {
    json: {
      items: [
        { id: "orders", name: "orders", kind: "table", estimated_rows: 120000, has_primary_key: true },
        { id: "log", name: "log", kind: "table", estimated_rows: null, has_primary_key: false },
      ],
      truncated: false,
    },
  },
};
