// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the Activity and alerts pages: see `page-pictures.ts`.
import { alertPages, LATE_PAGE } from "./alerts-stubs";
import { MONITORING_OVERRIDES, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "monitoring", path: "/w/acme/monitoring", ready: "Activity", at: NOW, overrides: MONITORING_OVERRIDES },
  { name: "alerts", path: "/w/acme/alerts", ready: "Activity", at: NOW, overrides: alertPages() },
  { name: "alert", path: LATE_PAGE, ready: "Late orders", at: NOW, overrides: alertPages({ query_changed: true }, 3) },
  { name: "alert-edit", path: `${LATE_PAGE}/edit`, ready: "Edit Late orders", at: NOW, overrides: alertPages() },
]);
