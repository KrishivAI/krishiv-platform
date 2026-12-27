// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the specs of the Queries pages share: the page opened on the stubs, and the answers they change.
// Queries and Query against the served `GET …/queries` (`QueryRecord`): the tasks of queries.notes.html (name
// a failure's error class; the Source filter; a shareable address; a phone) and the Query page's (what it took,
// its text, its job run), with its states (failed, not found). Cancel only for my own console statement's
// query, through that statement (someone else's has no cancel route yet); the plan, profile and error message wait
// for the engine's GetQuery route (the page leaves them out until the record holds them).
import { type Page } from "@playwright/test";
import { NOW, stubApi, type Overrides } from "./stubs";

export async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

export const listCalls = (stubs: Awaited<ReturnType<typeof stubApi>>) =>
  stubs.sent
    .filter((s) => s.method === "GET" && s.path === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries")
    .map((s) => new URL(s.request.url()).searchParams);
