// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Catalog text for the menu's and "+ New"'s ids; an id this console does not know is shown as it is. The Admin area's
// menu has its own (`admin.ts`).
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
  approvals: m.menuApprovals,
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
  data: m.groupData,
  run: m.groupRun,
};
/** A group's heading; a group without one (Home, the Admin area) has none. */
export const groupLabel = (id: string): string | undefined => GROUP[id]?.();

const NEW: Record<string, () => string> = {
  query: m.newQuery,
  notebook: m.newNotebook,
  dashboard: m.newDashboard,
  file: m.newFile,
  job: m.newJob,
  pipeline: m.newPipeline,
  alert: m.newAlert,
  compute: m.newCompute,
  table: m.newTable,
  ingest: m.newIngest,
  catalog: m.newCatalog,
  connection: m.newConnection,
};
export const newLabel = (kind: string): string => NEW[kind]?.() ?? kind;
