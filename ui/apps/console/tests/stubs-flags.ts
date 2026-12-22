// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's feature flags, for the API stub: one set for a workspace and for the organization, one with
// named values, one archived, and one the server no longer declares. A workspace reads `new_editor` on.
import type { Request } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";

type Flag = components["schemas"]["FlagView"];

const LIST = "/api/v1/org/flags";
const ORG = "org_01jde6x3rgf8xsrbaebxn7q33a";
const ACME = "ws_01jde6x3rgf8xsrbaebxn7q37a";

const flag = (key: string, more: Partial<Flag>): Flag => ({
  key,
  description: null,
  declared: true,
  variants: null,
  declared_default: false,
  default: null,
  client_visible: false,
  state: "active",
  version: 1,
  rules: [],
  ...more,
});

export const FLAGS: Flag[] = [
  flag("catalog_layout", {
    description: "How the catalog lists its objects",
    variants: ["compact", "wide"],
    declared_default: "compact",
    default: "wide",
    client_visible: true,
    version: 2,
  }),
  flag("fast_preview", {
    description: "Previews a table from its statistics first",
    declared_default: true,
    default: false,
    state: "archived",
    version: 4,
  }),
  flag("new_editor", {
    description: "The SQL editor with several result tabs",
    client_visible: true,
    version: 7,
    rules: [
      { scope: "org", scope_id: ORG, value: false, expires_at: "2026-11-20T17:00:00Z" },
      { scope: "workspace", scope_id: ACME, value: true, expires_at: "2027-01-15T08:00:00Z" },
    ],
  }),
  flag("old_menu", { declared: false, declared_default: null, default: true, version: 3 }),
];

/** Whether a DELETE is one of a flag or of a value set for a place: the server answers 204. */
export const isFlagDelete = (path: string): boolean =>
  /^\/api\/v1\/org\/flags\/[^/]+(\/rules\/[^/]+\/[^/]+)?$/.test(path);

/** The answer to a flags call; undefined when the path is none. */
export function flagAnswer(method: string, path: string, request: Request): unknown {
  if (method === "GET" && /^\/api\/v1\/w\/[^/]+\/flags$/.test(path))
    return { flags: { catalog_layout: "wide", new_editor: true } };
  if (method === "GET" && path === LIST) return { items: FLAGS };
  const match = /^\/api\/v1\/org\/flags\/([^/]+)(?:\/rules\/([^/]+)\/([^/]+))?$/.exec(path);
  const found = match && FLAGS.find((f) => f.key === match[1]);
  if (!found) return undefined;
  if (method === "GET" && !match[2]) return found;
  const next = { ...found, version: found.version + 1 };
  if (method === "PATCH" && !match[2]) return { ...next, ...(request.postDataJSON() as object) };
  if (method !== "PUT" || !match[2]) return undefined;
  const rest = found.rules.filter((r) => r.scope_id !== match[3]);
  return {
    ...next,
    rules: [...rest, { scope: match[2], scope_id: match[3], ...(request.postDataJSON() as object) }],
  };
}
