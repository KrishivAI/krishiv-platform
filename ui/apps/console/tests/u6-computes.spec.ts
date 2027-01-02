// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the computes pages: see `page-gates.ts`.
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
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: 23 },
]);
