// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the SQL editor: see `page-gates.ts`.
import { pageGates } from "./page-gates";
import { MAY_CREATE_JOB, MY_FILES_LOOKUP, MY_FILES_PAGE } from "./stubs";

// The left section lists the notebooks of the person's own files at opening.
const FILES = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/vol_mine/files";
const overrides = {
  ...MAY_CREATE_JOB,
  [MY_FILES_LOOKUP]: MY_FILES_PAGE[MY_FILES_LOOKUP] ?? [],
  [FILES]: MY_FILES_PAGE[FILES] ?? [],
};

pageGates([{ path: "/w/acme/sql", ready: "New query", controls: 19, overrides }]);
