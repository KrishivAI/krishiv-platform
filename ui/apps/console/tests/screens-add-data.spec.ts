// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of Add data, step by step: see `page-pictures.ts`.
import { test, type Page } from "@playwright/test";
import { TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { pagePictures } from "./page-pictures";
import { NOW, type Overrides } from "./stubs";

test.skip(!TABLE_LOADS_SERVED, "the table load routes are not served yet");

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const PATH = "/w/acme/catalog/__new-table?volume=main.sales.landing&path=readings.csv";
const OPERATION = {
  id: "op_1",
  kind: "table.load",
  target: { type: "volume", id: "vol_landing" },
  created_at: NOW,
};
const text = (name: string) => ({ name, type: "string", nullable: true, metadata: {} });
const LOADS: Overrides = {
  [`GET ${W}/lookup`]: {
    json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.sales.landing" }] },
  },
  [`GET ${W}/volumes/vol_landing/files/readings.csv/versions`]: {
    json: { versions: [{ version: "v1", size: 9, current: true, modified_at: NOW }] },
  },
  [`POST ${W}/table-loads`]: { status: 202, json: { ...OPERATION, state: "pending" } },
  // The check and the load are one operation here: both end well.
  [`GET ${W}/operations/op_1`]: {
    json: { ...OPERATION, state: "succeeded", progress: { step: "done", rows: 128400, table: "main.sales.readings" } },
  },
  [`GET ${W}/table-loads/op_1/preview`]: {
    json: {
      columns: ["device_id", "read_at", "temperature"].map(text),
      rows: Array.from({ length: 40 }, (_, i) => [
        `dev-${String(i + 1).padStart(4, "0")}`,
        "2026-11-27 08:00:00",
        i === 11 ? "n/a" : `${20 + (i % 9)}.5`,
      ]),
      limits: { rows: 1000, bytes: 1 << 20 },
    },
  },
};
const FAILED = {
  ...OPERATION,
  id: "op_2",
  state: "failed",
  error: {
    code: "invalid_request",
    class: "CAST_INVALID_INPUT",
    message: "Row 1,204 has “soon” in read_at, which is not a time.",
    support_id: "stub-load",
  },
};
const check = (page: Page) => page.getByRole("button", { name: "Check the columns" }).click();
async function load(page: Page) {
  await check(page);
  await page.getByLabel("Leave it empty").check();
  await page.getByRole("button", { name: "Load the file" }).click();
}

pagePictures([
  { name: "add-data", path: "/w/acme/catalog/__new-table", ready: "Add data", at: NOW },
  { name: "add-data-file", path: PATH, ready: "Add a file", at: NOW, overrides: LOADS },
  {
    name: "add-data-check",
    path: PATH,
    ready: "Check the columns",
    at: NOW,
    part: "table",
    overrides: LOADS,
    act: check,
  },
  { name: "add-data-done", path: PATH, ready: "File loaded", at: NOW, overrides: LOADS, act: load },
  {
    name: "add-data-failed",
    path: PATH,
    ready: "File not loaded",
    at: NOW,
    overrides: { ...LOADS, [`GET ${W}/operations/op_2`]: { json: FAILED } },
    act: async (page) => {
      await check(page);
      await page.getByLabel("Leave it empty").check();
      // The check's operation ended well: the load is one of its own.
      await page.route(
        (u) => u.pathname === `${W}/table-loads`,
        (route) => route.fulfill({ status: 202, json: { ...OPERATION, id: "op_2", state: "pending" } }),
      );
      await page.getByRole("button", { name: "Load the file" }).click();
    },
  },
]);
