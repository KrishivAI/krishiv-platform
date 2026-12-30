// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the files pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { MY_FILES_PAGE, SHARED_PAGE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/files", ready: "Files", controls: 20, part: ".fp-places ul", overrides: MY_FILES_PAGE },
  {
    path: "/w/acme/files/shared-with-me",
    ready: "Shared",
    // The link to the access requests is there once the server has them.
    controls: ACCESS_REQUESTS_SERVED ? 23 : 22,
    overrides: SHARED_PAGE,
  },
  {
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    controls: ACCESS_REQUESTS_SERVED ? 32 : 31,
    part: ".fp-files input[type=file]",
    overrides: MY_FILES_PAGE,
  },
]);
