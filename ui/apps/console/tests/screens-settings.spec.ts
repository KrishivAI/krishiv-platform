// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of a workspace's settings pages: see `page-pictures.ts`.
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { WORKSPACE_MAINTENANCE_PATH } from "./maintenance-stubs";
import { CAPABILITIES_BUDGETS, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  {
    name: "settings-overview",
    path: "/w/acme/settings",
    ready: "Settings",
    at: NOW,
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS },
    },
  },
  {
    name: "settings",
    path: "/w/acme/settings/general",
    ready: "General settings",
    at: NOW,
    reads: [WORKSPACE_MAINTENANCE_PATH],
  },
  // Not found until its routes are served (`secrets-unserved.spec.ts`).
  ...(SECRETS_SERVED ? [{ name: "secrets", path: "/w/acme/settings/secrets", ready: "Secrets", at: NOW }] : []),
  { name: "tags", path: "/w/acme/settings/tags", ready: "Tags", at: NOW },
  { name: "tag", path: "/w/acme/settings/tags/tag_level", ready: "sensitivity", at: NOW },
  { name: "webhooks", path: "/w/acme/settings/webhooks", ready: "Webhooks", at: NOW },
  // Not found until its routes are served (`compute-policies-unserved.spec.ts`).
  ...(COMPUTE_POLICIES_SERVED
    ? [{ name: "compute-policies", path: "/w/acme/settings/compute-policies", ready: "Compute policies", at: NOW }]
    : []),
]);
