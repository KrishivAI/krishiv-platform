// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's settings pages: see `page-gates.ts`.
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/settings", ready: "Settings", controls: 25 },
  { path: "/w/acme/settings/general", ready: "General settings", controls: 24 },
  // Not found until its routes are served (`secrets-unserved.spec.ts`).
  ...(SECRETS_SERVED ? [{ path: "/w/acme/settings/secrets", ready: "Secrets", controls: 19 }] : []),
  { path: "/w/acme/settings/tags", ready: "Tags", controls: 19 },
  { path: "/w/acme/settings/tags/tag_level", ready: "sensitivity", longReady: "sensitivity", controls: 21 },
  { path: "/w/acme/settings/webhooks", ready: "Webhooks", controls: 17 },
  // Not found until its routes are served (`compute-policies-unserved.spec.ts`).
  ...(COMPUTE_POLICIES_SERVED
    ? [{ path: "/w/acme/settings/compute-policies", ready: "Compute policies", controls: 18 }]
    : []),
]);
