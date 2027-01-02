// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's settings pages: see `page-gates.ts`.
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { mailSet } from "./mail-stubs";
import { pageGates } from "./page-gates";

pageGates([
  // With a mail server set up: the 404 that says there is none is a line in the browser's console.
  { path: "/w/acme/settings", ready: "Settings", controls: 27, overrides: mailSet() },
  { path: "/w/acme/settings/general", ready: "General settings", controls: 23 },
  // Not found until its routes are served (`secrets-unserved.spec.ts`).
  ...(SECRETS_SERVED ? [{ path: "/w/acme/settings/secrets", ready: "Secrets", controls: 16 }] : []),
  { path: "/w/acme/settings/tags", ready: "Tags", controls: 18 },
  { path: "/w/acme/settings/tags/tag_level", ready: "sensitivity", longReady: "sensitivity", controls: 20 },
  { path: "/w/acme/settings/webhooks", ready: "Webhooks", controls: 16 },
  // Not found until its routes are served (`compute-policies-unserved.spec.ts`).
  ...(COMPUTE_POLICIES_SERVED
    ? [{ path: "/w/acme/settings/compute-policies", ready: "Compute policies", controls: 17 }]
    : []),
]);
