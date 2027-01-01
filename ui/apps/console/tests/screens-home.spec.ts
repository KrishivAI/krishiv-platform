// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of a workspace's home and first-run pages: see `page-pictures.ts`.
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { BUSY_HOME, FIRST_DAY, INVITED } from "./home-stubs";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "workspace-home", path: "/w/acme", ready: "Home", part: "#home-continue", at: NOW, overrides: BUSY_HOME },
  { name: "workspace-home-first", path: "/w/acme", ready: "Home", part: "#home-after", at: NOW, overrides: FIRST_DAY },
  {
    name: "workspace-home-invited",
    path: "/w/acme",
    ready: "Home",
    part: "main h2 >> text=You cannot open any data yet",
    at: NOW,
    overrides: INVITED,
  },
  ...(ONBOARDING_SERVED
    ? [{ name: "workspace-onboarding", path: "/w/acme/onboarding", ready: "Set up with your agent" }]
    : []),
]);
