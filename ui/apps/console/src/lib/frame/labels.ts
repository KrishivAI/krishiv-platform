// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Catalog text for the menu's ids; an id this console does not know is shown as it is. "+ New" has its own (`new.ts`),
// and so has the Admin area's menu (`admin.ts`).
import * as m from "#lib/i18n/gen/frame.ts";

const MENU: Record<string, () => string> = {
  home: m.menuHome,
  catalog: m.menuCatalog,
  sql: m.menuSql,
  files: m.menuFiles,
  dashboards: m.menuDashboards,
  alerts: m.menuAlerts,
  jobs: m.menuJobs,
  pipelines: m.menuPipelines,
  computes: m.menuComputes,
  queries: m.menuQueries,
  monitoring: m.menuMonitoring,
  activity: m.menuActivity,
  access: m.menuAccess,
  requests: m.viewRequests,
  approvals: m.menuApprovals,
  admin: m.areaOrganization,
  audit: m.menuAudit,
  usage: m.menuUsage,
  settings: m.menuSettings,
  profile: m.myProfile,
  tokens: m.myTokens,
};
export const menuLabel = (id: string): string => MENU[id]?.() ?? id;

const GROUP: Record<string, () => string> = {
  explore: m.groupExplore,
  build: m.groupBuild,
  operate: m.groupOperate,
  manage: m.groupManage,
  people: m.groupPeople,
  data: m.groupData,
  run: m.groupRun,
};
/** A group's heading; a group without one (Home, the organization's pages) has none. */
export const groupLabel = (id: string): string | undefined => GROUP[id]?.();
