// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the computes pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/computes", ready: "Computes", controls: 13, part: ".k-page .k-list" },
  {
    path: "/w/acme/computes?open=etl-m",
    ready: /^(Computes|etl-m)$/,
    longReady: /^(\[.*\]|etl-m)$/,
    controls: 19,
    part: ".rd-set",
  },
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: ACCESS_REQUESTS_SERVED ? 30 : 29 },
  { path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", controls: 16 },
]);
