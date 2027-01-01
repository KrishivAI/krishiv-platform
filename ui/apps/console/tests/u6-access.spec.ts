// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the access and approvals pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { ACCESS_REQUESTS_PAGE, APPROVALS_OVERRIDES } from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/access", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 29 : 28 },
  {
    path: "/w/acme/access?tab=reach&object=table/main.ops.readings",
    ready: "Access",
    controls: ACCESS_REQUESTS_SERVED ? 23 : 22,
  },
  { path: "/w/acme/access?tab=reach", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 17 : 16 },
  { path: "/w/acme/access/m-1", ready: "Asha Rao", longReady: "Asha Rao", controls: 19 },
  {
    path: "/w/acme/approvals",
    ready: "Requests",
    controls: ACCESS_REQUESTS_SERVED ? 24 : 23,
    overrides: APPROVALS_OVERRIDES,
  },
  {
    path: `/w/acme/approvals/${WAITING_UPDATE}`,
    ready: "update_context_item",
    longReady: "update_context_item",
    controls: 14,
  },
  ...(ACCESS_REQUESTS_SERVED
    ? [
        {
          path: "/w/acme/access?tab=requests",
          ready: "Access requests",
          controls: 19,
          overrides: ACCESS_REQUESTS_PAGE,
        },
      ]
    : []),
]);
