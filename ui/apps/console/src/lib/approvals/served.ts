// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Approvals wait for the server's accept and reject routes (AM-T7b): until then a page that lists what an agent
// proposed could not decide on it. While false both addresses are not found. When the routes are in `openapi.json`,
// turn this on, take "AM-T7b" out of `api/served.test.ts` and give the page its menu entry (`frame/menu.ts`), under the
// id the capability report names it by.
export const APPROVALS_SERVED: boolean = false;
