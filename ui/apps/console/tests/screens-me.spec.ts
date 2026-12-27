// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the profile and tokens pages: see `page-pictures.ts`.
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "tokens", path: "/me/tokens", ready: "My tokens", at: NOW },
  { name: "profile", path: "/me", ready: "My profile", at: NOW },
]);
