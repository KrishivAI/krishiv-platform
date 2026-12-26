// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The audit trail's answers for Playwright (`AuditEntry`): two pages of records, one of each kind the page draws
// differently, the organization's own records, and the actions the server can record.
import type { components } from "../src/lib/api/schema.gen";

type Entry = components["schemas"]["AuditEntry"];

const ASHA = { id: "usr_01jde6x3rgf8xsrbaebxn7q35a", kind: "person", name: "Asha Rao" };
export const PRIYA = { id: "usr_01jde6x3rgf8xsrbaebxn7q35d", kind: "person", name: "Priya Shah" };

/** A grant, a refusal with its chain, a changed secret, a failure, a refused sign-in and the platform's own work. */
export const AUDIT_FIRST: Entry[] = [
  {
    id: "aud_01jf0a0000000000000000000a",
    at: "2026-11-28T17:32:10.120Z",
    source: "platform",
    action: "grant.create",
    outcome: "allowed",
    principal: ASHA,
    object: { kind: "table", id: "tbl_01jf0readings", name: "main.ops.readings" },
    client: "console",
    client_ip: "192.0.2.14",
    token_id: null,
    changes: [{ field: "privilege", from: null, to: "SELECT" }],
    details: { grantee: "data-eng" },
  },
  {
    id: "aud_01jf0a0000000000000000000b",
    at: "2026-11-28T17:20:44.002Z",
    source: "engine",
    action: "table.read",
    outcome: "denied",
    principal: PRIYA,
    actor: { id: "sp_01jde6x3rgf8xsrbaebxn7q3ac", kind: "agent", name: "nightly-report" },
    on_behalf_of: PRIYA.id,
    object: { kind: "table", id: "tbl_01jf0salaries", name: "main.hr.salaries" },
    privilege: "SELECT",
    reason_class: "NO_GRANT",
    repeat_count: 12,
    client: "engine",
    client_ip: "192.0.2.20",
    user_agent: "krishiv-cli/0.2.0",
    compute_id: "cmp-1",
    query_id: "q_01jf0salaries",
    support_id: "sup_7f3k2",
    chain: [
      { step: "owner", matched: false },
      { step: "grant", matched: false },
    ],
    changes: [],
    details: {},
  },
  {
    id: "aud_01jf0a0000000000000000000c",
    at: "2026-11-28T16:58:03.400Z",
    source: "platform",
    action: "secret.update",
    outcome: "allowed",
    principal: ASHA,
    object: { kind: "secret", id: "sec_01jf0warehouse", name: "warehouse-password" },
    client: "console",
    changes: [{ field: "value", from: "<changed>", to: "<changed>" }],
    details: {},
  },
  {
    id: "aud_01jf0a0000000000000000000d",
    at: "2026-11-28T15:11:29.000Z",
    source: "platform",
    action: "compute.start",
    outcome: "failed",
    principal: PRIYA,
    object: { kind: "compute", id: "cmp-1", name: "etl-m" },
    reason_class: "NO_CAPACITY",
    changes: [],
    details: {},
  },
  {
    id: "aud_01jf0a0000000000000000000e",
    at: "2026-11-28T14:02:51.000Z",
    source: "platform",
    action: "session.create",
    outcome: "denied",
    principal: null,
    object: null,
    changes: [],
    details: {},
  },
  {
    id: "aud_01jf0a0000000000000000000f",
    at: "2026-11-28T12:00:00.000Z",
    source: "platform",
    action: "compute.stop",
    outcome: "allowed",
    principal: null,
    object: { kind: "compute", id: "cmp-1", name: "etl-m" },
    changes: [],
    details: { reason: "idle" },
  },
];

export const AUDIT_SECOND: Entry[] = [
  {
    id: "aud_01jf0a0000000000000000000g",
    at: "2026-11-28T09:15:00.000Z",
    source: "platform",
    action: "workspace.update",
    outcome: "allowed",
    principal: ASHA,
    object: { kind: "workspace", id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme" },
    changes: [{ field: "name", from: "acme-dev", to: "acme" }],
    details: {},
  },
];

/** The installation's own records: of no organization, so nobody of one is named. */
export const INSTALLATION_AUDIT: Entry[] = [
  {
    id: "aud_01jf0c0000000000000000000a",
    at: "2026-11-28T09:00:00.000Z",
    source: "platform",
    action: "install_authority.create",
    outcome: "allowed",
    principal: null,
    object: { kind: "install_authority", id: "org_01jde6x3rgf8xsrbaebxn7q30a", name: null },
    changes: [],
    details: {},
  },
];

/** The organization's own records: people, teams, sign-in, workspaces, and a read of another person's records. */
export const ORG_AUDIT: Entry[] = [
  {
    id: "aud_01jf0b0000000000000000000a",
    at: "2026-11-28T17:30:00.000Z",
    source: "platform",
    action: "audit.search",
    outcome: "allowed",
    principal: ASHA,
    object: null,
    client: "console",
    client_ip: "192.0.2.14",
    changes: [],
    details: { principal: PRIYA.id },
  },
  {
    id: "aud_01jf0b0000000000000000000b",
    at: "2026-11-28T16:12:09.000Z",
    source: "platform",
    action: "team.member_add",
    outcome: "allowed",
    principal: ASHA,
    object: { kind: "team", id: "team_01jde6x3rgf8xsrbaebxn7q36b", name: "data-eng" },
    client: "console",
    changes: [{ field: "member", from: null, to: "Priya Shah" }],
    details: {},
  },
  {
    id: "aud_01jf0b0000000000000000000c",
    at: "2026-11-28T15:40:31.000Z",
    source: "platform",
    action: "session.sign_in",
    outcome: "denied",
    principal: null,
    object: null,
    client_ip: "192.0.2.77",
    repeat_count: 5,
    changes: [],
    details: {},
  },
  {
    id: "aud_01jf0b0000000000000000000d",
    at: "2026-11-28T11:05:00.000Z",
    source: "platform",
    action: "workspace.rename",
    outcome: "allowed",
    principal: PRIYA,
    object: { kind: "workspace", id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme" },
    client: "console",
    changes: [{ field: "name", from: "acme-dev", to: "acme" }],
    details: {},
  },
];

const action = (name: string, audited_read = false) => ({
  action: name,
  resource: name.split(".")[0] ?? "",
  verb: name.split(".")[1] ?? "",
  operations: [],
  audited_read,
  changes: [],
});

const ACTIONS = {
  actions: [
    action("audit.search", true),
    action("compute.start"),
    action("compute.stop"),
    action("grant.create"),
    action("secret.update"),
    action("session.create"),
    action("session.sign_in"),
    action("table.read"),
    action("team.member_add"),
    action("workspace.rename"),
    action("workspace.update"),
  ],
};

/** The answer for an audit path, else undefined. Only an object id narrows the records, as the specs need no more. */
export function auditAnswer(path: string, params: URLSearchParams): unknown {
  if (path === "/api/v1/audit/actions") return ACTIONS;
  if (path === "/api/v1/org/audit") return { items: ORG_AUDIT, next_page_token: null };
  if (path === "/api/v1/org/system/audit") return { items: INSTALLATION_AUDIT, next_page_token: null };
  const record = /^\/api\/v1\/(?:org|org\/system|w\/ws_01jde6x3rgf8xsrbaebxn7q37a)\/audit\/(aud_\w+)$/.exec(path)?.[1];
  if (record)
    return [...AUDIT_FIRST, ...AUDIT_SECOND, ...ORG_AUDIT, ...INSTALLATION_AUDIT].find((e) => e.id === record);
  if (path !== "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/audit") return undefined;
  if (params.get("page_token") === "more") return { items: AUDIT_SECOND, next_page_token: null };
  const object = params.get("object_id");
  if (object) return { items: AUDIT_FIRST.filter((e) => e.object?.id === object), next_page_token: null };
  return { items: AUDIT_FIRST, next_page_token: "more" };
}
