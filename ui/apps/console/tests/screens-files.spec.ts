// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the files pages: see `page-pictures.ts`.
import { FILES_PAGE, MY_FILES_PAGE, SHARED_PAGE, NO_VOLUMES, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  {
    name: "files",
    path: "/w/acme/files/main/raw/landing",
    ready: "landing",
    at: NOW,
    part: "ul[aria-label=Files]",
    overrides: FILES_PAGE,
  },
  {
    name: "files-shared",
    path: "/w/acme/files/shared-with-me",
    ready: "Shared",
    at: NOW,
    overrides: SHARED_PAGE,
  },
  {
    name: "files-volumes",
    path: "/w/acme/files",
    ready: "Data",
    at: NOW,
    part: "ul[aria-label=Volumes]",
    overrides: MY_FILES_PAGE,
  },
  { name: "files-empty", path: "/w/acme/files", ready: "Data", at: NOW, part: ".k-empty", overrides: NO_VOLUMES },
]);
