// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of a workspace's home and first-run pages: see `page-pictures.ts`.
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { BUSY_HOME } from "./home-stubs";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "workspace-home", path: "/w/acme", ready: "Good afternoon, Asha", at: NOW, overrides: BUSY_HOME },
  ...(ONBOARDING_SERVED
    ? [{ name: "workspace-onboarding", path: "/w/acme/onboarding", ready: "Set up with your agent" }]
    : []),
]);
