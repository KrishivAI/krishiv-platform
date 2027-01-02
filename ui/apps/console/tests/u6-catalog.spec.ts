// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the catalog pages: see `page-gates.ts`.
import {
  CONNECTION_SESSIONS_SERVED,
  CONNECTION_TEST_SERVED,
  FOREIGN_CATALOGS_SERVED,
  LINEAGE_SERVED,
  TABLE_LOADS_SERVED,
} from "../src/lib/catalog/served";
import {
  CAPABILITIES,
  CRM,
  DROPPED_PAGE,
  EXTERNAL,
  GRANTS,
  lookedUp,
  SCHEMA_PAGE,
  NOW,
  METRIC_VIEW_PAGE,
  VOLUME_PAGE,
  SLOTS,
} from "./stubs";
import { TABLE_HEALTH } from "./table-health";
import { TABLE_HISTORY } from "./table-history";
import { pageGates } from "./page-gates";
import { LINEAGE_PATH, lineagePage, NARROW } from "./stubs-lineage";

pageGates([
  // The catalog: the explorer, a schema's objects, a table, a volume's files, and what was dropped.
  { path: "/w/acme/catalog", ready: "Data", controls: 21, overrides: TABLE_HISTORY },
  {
    path: "/w/acme/catalog/main/sales",
    ready: "sales",
    longReady: "sales",
    controls: 24,
    part: ".k-grid",
    overrides: SCHEMA_PAGE,
  },
  {
    path: "/w/acme/catalog/main/sales/order",
    ready: "order",
    longReady: "order",
    controls: 17,
    part: ".cols li:nth-child(2)",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY },
  },
  {
    path: "/w/acme/catalog/main/sales/sales_metrics?tab=definition",
    ready: "sales_metrics",
    longReady: "sales_metrics",
    controls: 24,
    part: "table[aria-labelledby=mv-measures]",
    overrides: METRIC_VIEW_PAGE,
  },
  {
    path: "/w/acme/catalog/main/raw/landing",
    ready: "landing",
    longReady: "landing",
    controls: 23,
    part: ".o-panel input[type=file]",
    overrides: VOLUME_PAGE,
  },
  { path: "/w/acme/catalog/__deleted", ready: "Recently deleted", controls: 21, overrides: DROPPED_PAGE },
  ...(TABLE_LOADS_SERVED
    ? [
        { path: "/w/acme/catalog/__new-table", ready: "Add data", controls: 17 },
        {
          path: "/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv",
          ready: "Add a file",
          controls: 21,
          overrides: {
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
              json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
            },
          },
        },
      ]
    : []),
  // The workspace's branches: a row with its menu.
  {
    path: "/w/acme/catalog/__branches",
    ready: "Branches",
    controls: 17,
    part: "table",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/branches": {
        json: {
          items: [
            {
              id: "brn_dev",
              name: "dev",
              scope: "workspace",
              state: "live",
              created_by: "usr_asha",
              created_at: NOW,
              expires_at: "2026-12-31T09:00:00Z",
              warehouse: "acme@dev/<catalog>",
            },
          ],
        },
      },
    },
  },
  // External databases (J15.3): a new connection's form, the second step, and a connection's page.
  {
    path: "/w/acme/catalog/__connect",
    ready: FOREIGN_CATALOGS_SERVED ? "Register a database" : "New connection",
    controls: 16,
    part: ".x-kinds",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections": { json: { items: [] } },
    },
  },
  {
    path: "/w/acme/catalog/__connect?kind=postgres",
    ready: "New Postgres connection",
    controls: 31,
    part: "[id$='-secret_refs.password']",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections": { json: { items: [] } },
    },
  },
  {
    path: "/w/acme/catalog/__connect?connection=con_crm",
    ready: "Register a database",
    controls: CONNECTION_TEST_SERVED ? 23 : 22,
    part: "[id$='-schemas']",
    overrides: EXTERNAL,
  },
  {
    path: "/w/acme/catalog/__connections/con_crm",
    ready: "crm_pg",
    longReady: "crm_pg",
    controls: 22 + Number(CONNECTION_TEST_SERVED) + Number(FOREIGN_CATALOGS_SERVED),
    part: CONNECTION_SESSIONS_SERVED ? "table" : "h1",
    overrides: EXTERNAL,
  },
  {
    path: "/w/acme/catalog/__connections/con_crm?tab=changes",
    ready: "crm_pg",
    longReady: "crm_pg",
    controls: 26 + Number(FOREIGN_CATALOGS_SERVED),
    part: ".k-list",
    overrides: SLOTS,
  },
  {
    path: "/w/acme/catalog/__connections/con_crm/edit",
    ready: "Edit crm_pg",
    longReady: /^\[.*crm_pg.*\]$/,
    controls: 30,
    part: "[id$='-options.host']",
    overrides: EXTERNAL,
  },
  // A table's Access tab for a person with MANAGE: who has access, with a level to choose and Remove on the direct rows.
  {
    path: "/w/acme/catalog/main/sales/order?tab=grants",
    ready: "order",
    longReady: "order",
    controls: 24,
    part: ".sh-people select",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: GRANTS },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
      ...TABLE_HISTORY,
    },
  },
  // A table's History tab: the freshness and size of the table, its trend chart, and the commits.
  {
    path: "/w/acme/catalog/main/sales/order?tab=history",
    ready: "order",
    longReady: "order",
    controls: 22,
    part: ".db-plot svg",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      ...TABLE_HISTORY,
    },
  },
  // A table's Health tab: the grade and the reasons.
  {
    path: "/w/acme/catalog/main/sales/order?tab=health",
    ready: "order",
    longReady: "order",
    controls: 23,
    part: "#h-reasons",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY, ...TABLE_HEALTH },
  },
  { path: "/w/acme/catalog/__database/crm", ready: "crm", longReady: "crm", controls: 21, overrides: CRM },
  ...(LINEAGE_SERVED
    ? [
        {
          path: LINEAGE_PATH,
          ready: "order",
          longReady: "order",
          controls: 23,
          overrides: lineagePage(NARROW),
        },
      ]
    : []),
]);
