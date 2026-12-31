// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The first query a new person runs: the installed TPC-H sample by its three-part name, typed in the SQL editor, on
// the default compute. A real install, no stubs (playwright.live.config.ts).
import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";

const SAMPLE = "SELECT * FROM samples.tpch.customer LIMIT 10";

test("the SQL editor reads the installed sample data on the default compute", async ({ page, context, baseURL }) => {
  const session = JSON.parse(readFileSync(process.env.KRISHIV_LIVE_SESSION ?? "", "utf8")) as { cookie: string };
  const host = new URL(baseURL ?? "").hostname;
  await context.addCookies([
    { name: "krishiv_session", value: session.cookie, domain: host, path: "/", secure: true, httpOnly: true },
  ]);

  const answer = await page.request.get("/api/v1/org/workspaces", {
    headers: { Cookie: `krishiv_session=${session.cookie}` },
  });
  expect(answer.status()).toBe(200);
  const workspace = ((await answer.json()) as { items: { id: string }[] }).items[0]?.id;

  await page.goto(`/w/${workspace}/sql`);
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.insertText(SAMPLE);
  // The page names the compute that the query will use: a link while there is one, a picker while there are more.
  await expect(page.getByRole("main").getByLabel(/^Compute: default, /)).toBeVisible();
  const sent = page.waitForRequest((r) => r.method() === "POST" && new URL(r.url()).pathname.endsWith("/statements"));
  await page.getByRole("button", { name: "Run", exact: true }).click();
  expect((await sent).postDataJSON()).toMatchObject({ compute: "default" });

  // The header row and ten customers, or the error the person would read.
  const rows = page.getByRole("region", { name: "Result rows" }).getByRole("row");
  const failed = page.getByRole("alert");
  await expect(rows.first().or(failed.first())).toBeVisible({ timeout: 90_000 });
  expect(await failed.allInnerTexts()).toEqual([]);
  await expect(rows).toHaveCount(11, { timeout: 30_000 });
  await expect(page.getByRole("columnheader", { name: /c_custkey/ })).toBeVisible();
});
