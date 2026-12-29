// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the access and approvals pages: see `page-pictures.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { ACCESS_REQUESTS_PAGE, APPROVALS_OVERRIDES, NOW } from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "access", path: "/w/acme/access", ready: "Access", at: NOW },
  { name: "access-groups", path: "/w/acme/access?tab=groups", ready: "Access", at: NOW },
  {
    name: "access-reach-object",
    path: "/w/acme/access?tab=reach&object=table/main.ops.readings",
    ready: "Access",
    at: NOW,
  },
  { name: "access-reach", path: "/w/acme/access?tab=reach", ready: "Access", at: NOW },
  { name: "access-person", path: "/w/acme/access/m-1?object=table/main.ops.readings", ready: "Asha Rao", at: NOW },
  { name: "approvals", path: "/w/acme/approvals", ready: "Requests", at: NOW, overrides: APPROVALS_OVERRIDES },
  { name: "approval", path: `/w/acme/approvals/${WAITING_UPDATE}`, ready: "update_context_item", at: NOW },
  ...(ACCESS_REQUESTS_SERVED
    ? [
        {
          name: "access-requests",
          path: "/w/acme/access?tab=requests",
          ready: "Access requests",
          at: NOW,
          overrides: ACCESS_REQUESTS_PAGE,
        },
      ]
    : []),
]);
