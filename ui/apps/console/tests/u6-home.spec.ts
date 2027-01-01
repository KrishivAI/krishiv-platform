// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of a workspace's home and first-run pages: see `page-gates.ts`.
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { BUSY_HOME, FIRST_DAY, INVITED } from "./home-stubs";
import { CAPABILITIES, onboarding } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  // The two charts come last: their dashboard is read first, and their code is loaded for them.
  { path: "/w/acme", ready: "Home", controls: 27, part: ".db-panel >> nth=1", overrides: BUSY_HOME },
  {
    path: "/w/acme?state=first-day", // the query only names the state in the titles
    ready: "Home",
    controls: 15,
    part: "#home-after",
    overrides: FIRST_DAY,
  },
  { path: "/w/acme?state=invited", ready: "Home", controls: 10, part: "main h2 >> nth=0", overrides: INVITED },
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
