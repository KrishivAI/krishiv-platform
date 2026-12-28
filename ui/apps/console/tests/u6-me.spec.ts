// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the profile and tokens pages: see `page-gates.ts`.
import { pageGates } from "./page-gates";

pageGates([
  { path: "/me/tokens", ready: "My tokens", controls: 13 },
  { path: "/me", ready: "My profile", controls: 24 },
]);
