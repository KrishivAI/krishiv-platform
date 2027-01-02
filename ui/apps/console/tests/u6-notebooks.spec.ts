// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the notebook page: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { pageGates } from "./page-gates";
import { MY_FILES_LOOKUP, MY_FILES_PAGE } from "./stubs";

const FILES = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_mine/files";

pageGates([
  {
    path: "/w/acme/notebooks/fil_01jf0nbdaily",
    ready: "late devices",
    longReady: "late devices",
    controls: ACCESS_REQUESTS_SERVED ? 35 : 34,
    overrides: { [MY_FILES_LOOKUP]: MY_FILES_PAGE[MY_FILES_LOOKUP] ?? [], [FILES]: MY_FILES_PAGE[FILES] ?? [] },
  },
]);
