// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the computes pages: see `page-pictures.ts`.
import { CAPABILITIES_CREATE_COMPUTE, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "computes", path: "/w/acme/computes", ready: "Computes", at: NOW, part: ".k-page .k-list" },
  { name: "computes-open", path: "/w/acme/computes?open=etl-m", ready: /^(Computes|etl-m)$/, at: NOW, part: ".rd-set" },
  {
    name: "compute-new",
    path: "/w/acme/computes?new=1",
    ready: "Computes",
    part: "dialog[open] .cl-sizes",
    at: NOW,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { name: "compute", path: "/w/acme/computes/etl-m", ready: "etl-m", at: NOW },
  { name: "compute-edit", path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", at: NOW },
]);
