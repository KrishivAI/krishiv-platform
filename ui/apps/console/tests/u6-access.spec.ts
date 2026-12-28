// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the access and approvals pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { ACCESS_REQUESTS_PAGE, APPROVALS_OVERRIDES } from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/access", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 30 : 29 },
  {
    path: "/w/acme/access?tab=reach&object=table/main.ops.readings",
    ready: "Access",
    controls: ACCESS_REQUESTS_SERVED ? 24 : 23,
  },
  { path: "/w/acme/access?tab=reach", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 18 : 17 },
  { path: "/w/acme/access/m-1", ready: "Asha Rao", longReady: "Asha Rao", controls: 19 },
  { path: "/w/acme/approvals", ready: "Requests", controls: 25, overrides: APPROVALS_OVERRIDES },
  {
    path: `/w/acme/approvals/${WAITING_UPDATE}`,
    ready: "update_context_item",
    longReady: "update_context_item",
    controls: 17,
  },
  ...(ACCESS_REQUESTS_SERVED
    ? [
        {
          path: "/w/acme/access?tab=requests",
          ready: "Access",
          controls: 24,
          overrides: ACCESS_REQUESTS_PAGE,
        },
      ]
    : []),
]);
