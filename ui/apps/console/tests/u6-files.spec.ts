// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the files pages: see `page-gates.ts`.
import { MY_FILES_PAGE, SHARED_PAGE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/files", ready: "Files", controls: 21, part: ".fp-places ul", overrides: MY_FILES_PAGE },
  { path: "/w/acme/files/shared-with-me", ready: "Shared", controls: 23, overrides: SHARED_PAGE },
  {
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    controls: 31,
    part: ".fp-files input[type=file]",
    overrides: MY_FILES_PAGE,
  },
]);
