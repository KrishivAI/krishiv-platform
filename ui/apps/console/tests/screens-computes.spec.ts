// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the computes pages: see `page-pictures.ts`.
import { CAPABILITIES_CREATE_COMPUTE, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "computes", path: "/w/acme/computes", ready: "Computes", at: NOW },
  {
    name: "compute-new",
    path: "/w/acme/computes/new",
    ready: "New compute",
    at: NOW,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { name: "compute", path: "/w/acme/computes/etl-m", ready: "etl-m", at: NOW },
  { name: "compute-edit", path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", at: NOW },
]);
