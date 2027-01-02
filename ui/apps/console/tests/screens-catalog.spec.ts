// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the catalog pages: see `page-pictures.ts`.
import {
  CONNECTION_SESSIONS_SERVED,
  FOREIGN_CATALOGS_SERVED,
  LINEAGE_SERVED,
  TABLE_LOADS_SERVED,
} from "../src/lib/catalog/served";
import {
  CAPABILITIES,
  DROPPED_PAGE,
  EXTERNAL,
  GRANTS,
  lookedUp,
  SCHEMA_PAGE,
  NO_VOLUMES,
  NOW,
  METRIC_VIEW_PAGE,
  VOLUME_PAGE,
  SLOTS,
} from "./stubs";
import { TABLE_HEALTH } from "./table-health";
import { TABLE_HISTORY } from "./table-history";
import { pagePictures } from "./page-pictures";
import { DATASET_PAGE, DATASET_PATH } from "./stubs-datasets";
import { LINEAGE_PATH, lineagePage } from "./stubs-lineage";

// A person who may create connections, in a workspace that has none.
const MAY_CONNECT = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections": { json: { items: [] } },
};

const GRANTED = { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: GRANTS } };
const MANAGED = {
  "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
};

pagePictures([
  {
    name: "catalog",
    path: "/w/acme/catalog",
    ready: "Data",
    at: NOW,
    part: ".dt-schema .k-list",
    overrides: TABLE_HISTORY,
  },
  { name: "catalog-empty", path: "/w/acme/catalog", ready: "Data", at: NOW, part: ".k-empty", overrides: NO_VOLUMES },
  {
    name: "catalog-open",
    path: "/w/acme/catalog?open=tbl_order",
    ready: /^(Data|order)$/,
    at: NOW,
    part: ".rd-set",
    overrides: TABLE_HISTORY,
  },
  {
    name: "catalog-schema",
    path: "/w/acme/catalog/main/sales",
    ready: "sales",
    at: NOW,
    part: "table",
    overrides: SCHEMA_PAGE,
  },
  {
    name: "catalog-table",
    path: "/w/acme/catalog/main/sales/order",
    ready: "order",
    at: NOW,
    overrides: lookedUp("tbl_order", "table", "main.sales.order"),
  },
  {
    name: "catalog-table-history",
    path: "/w/acme/catalog/main/sales/order?tab=history",
    ready: "order",
    at: NOW,
    part: ".db-plot svg",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY },
  },
  {
    name: "catalog-table-health",
    path: "/w/acme/catalog/main/sales/order?tab=health",
    ready: "order",
    at: NOW,
    part: "table[aria-labelledby=h-reasons]",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HEALTH },
  },
  // The Access tab: for a reader, and for whoever manages the object.
  {
    name: "catalog-table-access",
    path: "/w/acme/catalog/main/sales/order?tab=grants",
    ready: "order",
    at: NOW,
    part: ".al-people[aria-labelledby$='-p']",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...GRANTED },
  },
  {
    name: "catalog-table-access-manage",
    path: "/w/acme/catalog/main/sales/order?tab=grants",
    ready: "order",
    at: NOW,
    part: ".sh-people:not([aria-labelledby])",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...GRANTED, ...MANAGED },
  },
  {
    name: "catalog-metric-view",
    path: "/w/acme/catalog/main/sales/sales_metrics?tab=definition",
    ready: "sales_metrics",
    at: NOW,
    part: "table[aria-labelledby=mv-measures]",
    overrides: METRIC_VIEW_PAGE,
  },
  {
    name: "catalog-updates",
    path: DATASET_PATH,
    ready: "orders_by_day",
    at: NOW,
    part: "ul[aria-labelledby=u-history]",
    overrides: DATASET_PAGE,
  },
  {
    name: "catalog-files",
    path: "/w/acme/catalog/main/raw/landing",
    ready: "landing",
    at: NOW,
    part: ".o-panel input[type=file]",
    overrides: VOLUME_PAGE,
  },
  {
    name: "catalog-deleted",
    path: "/w/acme/catalog/__deleted",
    ready: "Recently deleted",
    at: NOW,
    overrides: DROPPED_PAGE,
  },
  ...(TABLE_LOADS_SERVED
    ? [{ name: "catalog-new-table", path: "/w/acme/catalog/__new-table", ready: "Load data", at: NOW }]
    : []),
  {
    name: "catalog-connect-kinds",
    path: "/w/acme/catalog/__connect",
    ready: FOREIGN_CATALOGS_SERVED ? "Register a database" : "New connection",
    at: NOW,
    part: ".x-kinds",
    overrides: MAY_CONNECT,
  },
  {
    name: "catalog-connect-new",
    path: "/w/acme/catalog/__connect?kind=postgres",
    ready: "New Postgres connection",
    at: NOW,
    part: "[id$='-secret_refs.password']",
    overrides: MAY_CONNECT,
  },
  {
    name: "catalog-connect",
    path: "/w/acme/catalog/__connect?connection=con_crm",
    ready: "Register a database",
    at: NOW,
    part: "[id$='-schemas']",
    overrides: EXTERNAL,
  },
  {
    name: "catalog-connection",
    path: "/w/acme/catalog/__connections/con_crm",
    ready: "crm_pg",
    at: NOW,
    part: CONNECTION_SESSIONS_SERVED ? "table" : "h1",
    overrides: EXTERNAL,
  },
  {
    name: "catalog-connection-changes",
    path: "/w/acme/catalog/__connections/con_crm?tab=changes",
    ready: "crm_pg",
    at: NOW,
    part: ".k-list",
    overrides: SLOTS,
  },
  ...(LINEAGE_SERVED
    ? [{ name: "catalog-lineage", path: LINEAGE_PATH, ready: "order", at: NOW, overrides: lineagePage() }]
    : []),
  {
    name: "catalog-connection-edit",
    path: "/w/acme/catalog/__connections/con_crm/edit",
    ready: "Edit crm_pg",
    at: NOW,
    part: "[id$='-options.host']",
    overrides: EXTERNAL,
  },
]);
