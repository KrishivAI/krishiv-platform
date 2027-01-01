// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the computes pages: see `page-gates.ts`.
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/computes", ready: "Computes", controls: 14, part: ".k-page .k-list" },
  {
    path: "/w/acme/computes?open=etl-m",
    ready: /^(Computes|etl-m)$/,
    longReady: /^(\[.*\]|etl-m)$/,
    controls: 20,
    part: ".rd-set",
  },
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: 24 },
]);
