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
    await expect(page.getByRole("region", { name: "SQL of the query" })).toContainText("USING (device_id)");
    const main = page.getByRole("main");
    await expect(main).toContainText(/Duration\s*1\.4 s/);
    const fact = (label: string) =>
      page.locator(".k-facts > div", { has: page.locator("dt", { hasText: label }) }).locator("dd");
    await expect(fact("Data read")).toHaveText("312 MiB");
    await expect(fact("Rows read")).toHaveText("24");
    await expect(main).toContainText(/CPU time\s*9\.8 s/);
    // What a reader of the link gets is said before it is copied.
    await expect(page.getByText("People you send the link to see the query, not its result.")).toBeVisible();
    const connected = page.getByRole("complementary", { name: "Connected" });
    await expect(connected.getByRole("link", { name: "default" })).toHaveAttribute("href", "/w/acme/computes/default");
    await expect(connected.getByRole("link")).toHaveCount(1);
    // The engine's profile and plan have no served route yet: nothing stands in for them.
    await expect(page.getByRole("heading", { name: "Profile" })).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "Plan" })).toHaveCount(0);
  });

  test("a link that names the compute and the session reads that query", async ({ page }) => {
    const read = page.waitForRequest((r) => new URL(r.url()).pathname.endsWith("/queries/q_7f3a91"));
    await open(page, "/w/acme/queries/q_7f3a91?compute=cmp-2&session=s-1");
    expect(new URL((await read).url()).search).toBe("?compute=cmp-2&session=s-1");
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Which devices reported late yesterday?");
  });

  test("a job's query links the run it belongs to", async ({ page }) => {
    await open(page, "/w/acme/queries/q_7f3a91", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/queries/q_7f3a91": {
        json: { ...QUERY_RECORD, job_id: "job_daily_device_stats", job_run_id: "run_7" },
      },
    });
    await expect(
      page.getByRole("complementary", { name: "Connected" }).getByRole("link", { name: "Job run" }),
    ).toHaveAttribute("href", "/w/acme/jobs/job_daily_device_stats/runs/run_7");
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
    await expect(page.getByText("Only people who can manage the compute see its text.")).toBeVisible();
  });

  test("an id the person may not see is one not-found page", async ({ page }) => {
    await open(page, "/w/acme/queries/q_nope");
    await expect(page.getByRole("heading", { level: 1, name: "No such query" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Back to Queries" })).toHaveAttribute("href", "/w/acme/queries");
  });
});
