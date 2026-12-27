// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the projects pages: see `page-pictures.ts`.
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "projects", path: "/w/acme/projects", ready: "Projects", at: NOW },
  { name: "project-target", path: "/w/acme/projects/sales/targets/prod", ready: "sales, target prod", at: NOW },
  {
    name: "project-deployment",
    path: "/w/acme/projects/sales/targets/prod/deployments/pdep_3",
    ready: "Deployment c3c3c3c3c3c3",
    at: NOW,
  },
  ...(DRIFT_SERVED
    ? [
        {
          name: "project-drift",
          path: "/w/acme/projects/sales/targets/prod/drift",
          ready: "Changes outside the project",
          at: NOW,
        },
      ]
    : []),
]);
