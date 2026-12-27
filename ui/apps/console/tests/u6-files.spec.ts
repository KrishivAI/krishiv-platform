// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the files pages: see `page-gates.ts`.
import { FILES_PAGE, SHARED_PAGE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/files", ready: "Files", controls: 17, part: ".fp-places ul", overrides: FILES_PAGE },
  { path: "/w/acme/files/shared-with-me", ready: "Shared", controls: 21, overrides: SHARED_PAGE },
  {
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    controls: 27,
    part: ".fp-files input[type=file]",
    overrides: FILES_PAGE,
  },
]);
