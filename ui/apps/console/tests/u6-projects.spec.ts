// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the projects pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/projects", ready: "Projects", controls: ACCESS_REQUESTS_SERVED ? 20 : 19 },
  {
    path: "/w/acme/projects/sales/targets/prod",
    ready: "sales, target prod",
    longReady: /sales/,
    controls: (DRIFT_SERVED ? 21 : 20) + (ACCESS_REQUESTS_SERVED ? 1 : 0),
  },
  {
    path: "/w/acme/projects/sales/targets/prod/deployments/pdep_3",
    ready: "Deployment c3c3c3c3c3c3",
    longReady: /c3c3c3c3c3c3/,
    controls: ACCESS_REQUESTS_SERVED ? 21 : 20,
  },
  ...(DRIFT_SERVED
    ? [
        {
          path: "/w/acme/projects/sales/targets/prod/drift",
          ready: "Changes outside the project",
          controls: 19,
        },
      ]
    : []),
]);
