// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the notebook page: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { pageGates } from "./page-gates";

pageGates([
  {
    path: "/w/acme/notebooks/fil_01jf0nbdaily",
    ready: "late devices",
    longReady: "late devices",
    controls: ACCESS_REQUESTS_SERVED ? 36 : 35,
  },
]);
