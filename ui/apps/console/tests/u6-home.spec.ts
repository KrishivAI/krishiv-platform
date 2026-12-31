// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's home and first-run pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { CAPABILITIES, onboarding } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme", ready: "Good afternoon, Asha", controls: ACCESS_REQUESTS_SERVED ? 16 : 15 },
  // First run: three steps left, each with its name as a button, the first one open with the MCP commands; help and a menu in the head.
  ...(ONBOARDING_SERVED
    ? [
        {
          path: "/w/acme/onboarding",
          ready: "Set up with your agent",
          controls: 28,
          // With the right to create a connection, so the connection form's entry is audited too.
          overrides: {
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding": { json: onboarding(2) },
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
              json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
            },
          },
        },
      ]
    : []),
]);
