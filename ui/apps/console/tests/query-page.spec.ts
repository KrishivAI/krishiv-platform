// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page of one query.
import { expect, test } from "@playwright/test";
import { QUERY_RECORD } from "./stubs";
import { open } from "./queries-page";

test.describe("the Query page", () => {
  test("names what the query took, where it ran and its text", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Which devices reported late yesterday?");
    const stats = page.getByLabel("What the query took");
    await expect(stats).toContainText(/Data read\s*312 MiB/);
    await expect(stats).toContainText(/Wall time\s*1\.4 s/);
    await expect(stats).toContainText(/CPU time\s*9\.8 s/);
    await expect(stats).toContainText(/Rows read\s*24/);
    const where = page.getByRole("complementary");
    await expect(where.getByRole("link", { name: "default" })).toHaveAttribute("href", "/w/acme/computes/default");
    // The engine's profile and plan have no served route yet: the record says it holds none.
    await expect(page.getByText("Query profiles are not shown here yet.")).toBeVisible();
    await page.getByRole("tab", { name: "Profile" }).focus();
    await page.keyboard.press("End");
    await expect(page.getByRole("tabpanel")).toContainText("USING (device_id)");
  });

  test("a failed query shows its error class and what to do", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91": {
        json: { ...QUERY_RECORD, state: "failed", error_class: "INSUFFICIENT_PERMISSIONS" },
      },
    });
    const panel = page.getByRole("region", { name: "The query failed" });
    await expect(panel).toContainText("INSUFFICIENT_PERMISSIONS");
    await expect(panel).toContainText("Your access does not include something this statement needs.");
    await expect(panel).not.toContainText("Where");
    await expect(panel.getByText("Why can't I?")).toHaveCount(0);
  });

  test("a query its compute reported is marked, and says why its text is missing", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91": {
        json: { ...QUERY_RECORD, reported_by: "compute", statement_hidden: true, statement_text: null },
      },
    });
    await expect(page.getByText("Reported by the compute", { exact: true })).toBeVisible();
    await page.getByRole("tab", { name: "Profile" }).focus();
    await page.keyboard.press("End");
    await expect(page.getByRole("tabpanel")).toContainText("Only people who can manage the compute see its text.");
  });

  test("an id the person may not see is one not-found page", async ({ page }) => {
    await open(page, "/w/acme/queries/q_nope");
    await expect(page.getByRole("heading", { level: 1, name: "No such query" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Back to Queries" })).toHaveAttribute("href", "/w/acme/queries");
  });
});
