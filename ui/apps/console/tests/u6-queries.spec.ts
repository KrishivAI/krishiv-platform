// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the queries pages: see `page-gates.ts`.
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/queries", ready: "Activity", controls: 27 },
  {
    path: "/w/acme/queries/q_7f3a91",
    ready: "Which devices reported late yesterday?",
    longReady: "Which devices reported late yesterday?",
    controls: 18,
  },
]);
