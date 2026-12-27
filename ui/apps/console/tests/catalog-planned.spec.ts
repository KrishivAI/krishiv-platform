// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Catalog tests that wait for the server: each is `fixme` and names the step it will check.
import { test } from "@playwright/test";

test.describe("data in", () => {
  test.fixme("metric views: the page follows the server's shapes", () => {});
});

// The second part (governance, cost and admin pages): `fixme` until the API's shapes are there.
test.describe("governed access", () => {
  test.fixme("tag a column PII from the table page's Columns tab", () => {});
  test.fixme("a tag-based mask and a row filter: create, then the Columns tab says 'masked for you'", () => {});
  test.fixme("hidden means absent: an object without USE is not in the tree, the search or a 404 page", () => {});
});

test.describe("cost control", () => {
  test.fixme("a team budget with a webhook: set it, see spend against it, the fired alert listed", () => {});
  test.fixme("cost per team and per query_tag on the Usage page", () => {});
  test.fixme("admin H2 secrets, H3 compute policies (a size refused), H4 notifications, H6 system health", () => {});
});
