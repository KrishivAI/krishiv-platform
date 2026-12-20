// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Catalog text for the menu's and "+ New"'s ids; an id this console does not know is shown as it is.
import * as m from "#lib/i18n/gen/frame.ts";

export function menuLabel(id: string): string {
  switch (id) {
    case "home":
      return m.menuHome();
    case "catalog":
      return m.menuCatalog();
    case "sql":
      return m.menuSql();
    case "files":
      return m.menuFiles();
    case "dashboards":
      return m.menuDashboards();
    case "alerts":
      return m.menuAlerts();
    case "jobs":
      return m.menuJobs();
    case "pipelines":
      return m.menuPipelines();
    case "computes":
      return m.menuComputes();
    case "queries":
      return m.menuQueries();
    case "access":
      return m.menuAccess();
    case "audit":
      return m.menuAudit();
    case "usage":
      return m.menuUsage();
    case "settings":
      return m.menuSettings();
    case "people":
      return m.menuPeople();
    case "teams":
      return m.menuTeams();
    case "service-principals":
      return m.menuServicePrincipals();
    case "sign-in":
      return m.menuSignIn();
    case "profile":
      return m.myProfile();
    case "tokens":
      return m.myTokens();
    default:
      return id;
  }
}

export function newLabel(kind: string): string {
  switch (kind) {
    case "query":
      return m.newQuery();
    case "notebook":
      return m.newNotebook();
    case "file":
      return m.newFile();
    case "job":
      return m.newJob();
    case "pipeline":
      return m.newPipeline();
    case "compute":
      return m.newCompute();
    case "table":
      return m.newTable();
    case "ingest":
      return m.newIngest();
    case "catalog":
      return m.newCatalog();
    case "connection":
      return m.newConnection();
    default:
      return kind;
  }
}
