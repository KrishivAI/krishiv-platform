// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the computes pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { CAPABILITIES_CREATE_COMPUTE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/computes", ready: "Computes", controls: 25, part: ".k-page .k-list" },
  {
    path: "/w/acme/computes?open=etl-m",
    ready: /^(Computes|etl-m)$/,
    longReady: /^(\[.*\]|etl-m)$/,
    controls: 25,
    part: ".rd-set",
  },
  {
    path: "/w/acme/computes?new=1",
    ready: "Computes",
    part: "dialog[open] .cl-sizes",
    controls: 8,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: ACCESS_REQUESTS_SERVED ? 36 : 35 },
  { path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", controls: 22 },
]);
