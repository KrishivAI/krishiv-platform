// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the computes pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { CAPABILITIES_CREATE_COMPUTE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/computes", ready: "Computes", controls: 24 },
  {
    path: "/w/acme/computes/new",
    ready: "New compute",
    controls: ACCESS_REQUESTS_SERVED ? 24 : 23,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: ACCESS_REQUESTS_SERVED ? 35 : 34 },
  { path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", controls: 21 },
]);
