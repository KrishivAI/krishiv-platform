// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the files pages: see `page-pictures.ts`.
import { FILES_PAGE, SHARED_PAGE, NO_VOLUMES, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  {
    name: "files",
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    at: NOW,
    part: ".fp-files input[type=file]",
    overrides: FILES_PAGE,
  },
  {
    name: "files-shared",
    path: "/w/acme/files/shared-with-me",
    ready: "Shared",
    at: NOW,
    overrides: SHARED_PAGE,
  },
  { name: "files-empty", path: "/w/acme/files", ready: "Files", at: NOW, part: ".k-empty", overrides: NO_VOLUMES },
]);
