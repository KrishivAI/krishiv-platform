// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's home and first-run pages: see `page-gates.ts`.
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { CAPABILITIES, onboarding } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme", ready: "Good afternoon, Asha", controls: 18 },
  // First run: three steps left, the MCP commands, the sample button and the connection form's entry shown.
  ...(ONBOARDING_SERVED
    ? [
        {
          path: "/w/acme/onboarding",
          ready: "Set up with your agent",
          controls: 22,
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
