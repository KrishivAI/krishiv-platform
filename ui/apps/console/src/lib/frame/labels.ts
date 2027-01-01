// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Catalog text for the menu's ids; an id this console does not know is shown as it is. "+ New" has its own (`new.ts`),
// and so have the pages of the settings (`settings-pages.ts`).
import * as m from "#lib/i18n/gen/frame.ts";

const MENU: Record<string, () => string> = {
  home: m.menuHome,
  data: m.menuData,
  catalog: m.menuCatalog,
  sql: m.menuSql,
  files: m.menuFiles,
  dashboards: m.menuDashboards,
  alerts: m.menuAlerts,
  jobs: m.menuJobs,
  pipelines: m.menuPipelines,
  computes: m.menuComputes,
  queries: m.menuQueries,
  runs: m.menuRuns,
  monitoring: m.menuMonitoring,
  activity: m.menuActivity,
  access: m.menuAccess,
  requests: m.menuRequests,
  approvals: m.menuApprovals,
  admin: m.menuSettings,
  audit: m.menuAudit,
  usage: m.menuUsage,
  settings: m.menuGeneral,
  profile: m.myProfile,
  tokens: m.myTokens,
};
export const menuLabel = (id: string): string => MENU[id]?.() ?? id;
