// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home (`GET …/home`): what to start with for a first visit, the last work and the default compute after it.
import { expect, test } from "@playwright/test";
import { CAPABILITIES, HOME, NOW, stubApi, WORKSPACE } from "./stubs";

const HOME_READ = `GET /api/v1/w/${WORKSPACE.id}/home`;
const QUERIES_READ = `GET /api/v1/w/${WORKSPACE.id}/queries`;
const CAPS_READ = `GET /api/v1/w/${WORKSPACE.id}/me/capabilities`;

test("a first visit offers the sample data, a connection, the laptop and an agent", async ({ page }) => {
  await stubApi(page, {
    [HOME_READ]: {
      json: {
        ...HOME,
        recent: [],
        compute: null,
        first_steps: { ...HOME.first_steps, done: 0, steps: HOME.first_steps.steps.map((s) => ({ ...s, at: null })) },
      },
    },
    [CAPS_READ]: { json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } } },
  });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  const start = main.getByRole("region", { name: "Get started" });
  await expect(start.getByRole("button", { name: "Load sample data" })).toBeVisible();
  await expect(start.getByRole("link", { name: "Connect a database" })).toHaveAttribute(
    "href",
    "/w/acme/catalog/__connect",
  );
  await expect(start.getByText("krishiv login", { exact: true })).toBeVisible();
  await expect(start.getByText(/^http.*\/w\/acme\/mcp$/)).toBeVisible();
  // A long line scrolls inside its box, so the keyboard must reach each box.
  for (const name of ["Connect from your laptop", "Connect an agent"]) {
    const box = start.locator("pre").and(page.getByRole("region", { name }));
    await box.focus();
    await expect(box).toBeFocused();
  }
  await expect(main.getByText("Done", { exact: true })).toHaveCount(0);
  await expect(main.getByRole("heading", { name: "Recent work" })).toHaveCount(0);
  await expect(main.getByRole("heading", { name: "Default compute" })).toHaveCount(0);
});

test("a returning person sees their last three items, failed runs and the default compute", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const run = { kind: "run" as const, id: "run_1", state: "failed", at: "2026-11-28T16:00:00Z" };
  const stubs = await stubApi(page, { [HOME_READ]: { json: { ...HOME, failed_runs: [run] } } });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  const recent = main.getByRole("region", { name: "Recent work" });
  await expect(recent.getByRole("listitem")).toHaveCount(3);
  await expect(recent.getByRole("link", { name: /^SELECT region, percentile/ })).toHaveAttribute(
    "href",
    /^\/w\/acme\/queries\/./,
  );
  await expect(recent.getByRole("listitem").nth(1)).toContainText("Failed");
  await expect(recent.getByRole("listitem").nth(1).getByRole("link")).toHaveCount(0);
  await expect(recent.getByRole("link", { name: "All queries" })).toHaveAttribute("href", "/w/acme/queries");
  await expect(main.getByRole("region", { name: "Failed runs" }).getByRole("listitem")).toContainText("Job run");
  const compute = main.getByRole("region", { name: "Default compute" });
  await expect(compute.getByRole("link", { name: "default" })).toHaveAttribute("href", "/w/acme/computes/default");
  await expect(compute).toContainText("after 30 minutes without a query");
  // An agent's sign-in is the one step the server knows as done; a connection needs a right this person lacks.
  await expect(main.getByText("Done", { exact: true })).toHaveCount(1);
  await expect(main.getByRole("link", { name: "Connect a database" })).toHaveCount(0);
  const names = stubs.sent.find((s) => s.path.endsWith("/queries"));
  expect(new URL(names?.request.url() ?? "").searchParams.get("person")).toBe("m-1");
});

test("a query list that cannot be read leaves the recent work without names", async ({ page }) => {
  await stubApi(page, { [QUERIES_READ]: { status: 500, json: { error: { code: "internal", message: "x" } } } });
  await page.goto("/w/acme");
  const recent = page.getByRole("main").getByRole("region", { name: "Recent work" });
  await expect(recent.getByRole("listitem")).toHaveCount(3);
  await expect(recent.getByRole("listitem").first()).toContainText("Query");
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Home that cannot be read says so and still offers the start", async ({ page }) => {
  await stubApi(page, { [HOME_READ]: { status: 500, json: { error: { code: "internal", message: "x" } } } });
  await page.goto("/w/acme");
  const main = page.getByRole("main");
  await expect(main.getByRole("alert")).toBeVisible();
  await expect(main.getByRole("button", { name: "Load sample data" })).toBeVisible();
});
