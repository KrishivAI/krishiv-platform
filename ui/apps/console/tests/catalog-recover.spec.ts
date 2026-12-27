// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Recently deleted: recovering a dropped schema, table or catalog.
import { expect, test } from "@playwright/test";
import { fitsEverywhere } from "./widths";
import { open, DROPPED, refusal, row } from "./catalog-page";

const undropped = (id: string, kind: string, full_name: string, restored_children = 0, expired_children = 0) => ({
  id,
  kind,
  full_name,
  restored_children,
  expired_children,
  grants: 3,
  version: 4,
});

test.describe("recover a dropped schema", () => {
  test("find it in Recently deleted: the schema with its table under it, days left", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
    });
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Recently deleted");
    await expect(page.getByText("stay here for 7 days")).toBeVisible();
    const rows = page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem");
    await expect(rows).toHaveCount(2);
    await expect(rows.first()).toContainText("main.sales");
    await expect(rows.first()).toContainText("6 days left");
    await expect(rows.first()).toContainText("1 object with it");
    await expect(rows.first()).toContainText("by Asha Rao");
    await expect(rows.nth(1)).toContainText("main.scratch.tmp");
    await expect(rows.nth(1)).not.toContainText(" by ");
  });

  test("UNDROP the schema: one call by id, the tree and its grants come back", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop": {
        json: undropped("sch_sales", "schema", "main.sales", 1),
      },
    });
    await row(page, "main.sales").getByRole("button", { name: "Undrop" }).click();
    await expect
      .poll(() => stubs.sent.filter((s) => s.method === "POST" && s.path.endsWith(":undrop")).map((s) => s.path))
      .toEqual(["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop"]);
    const undropCall = stubs.sent.find((s) => s.path.endsWith(":undrop"));
    expect(undropCall?.request.postDataJSON()).toEqual({ as_name: null });
    expect(undropCall?.request.headers()["idempotency-key"]).toBeTruthy();
    const status = page.getByRole("status").filter({ hasText: "is back" });
    await expect(status).toContainText("main.sales is back with its grants and 1 object.");
    await expect(status.getByRole("link", { name: "Open it" })).toHaveAttribute("href", "/w/acme/catalog/main/sales");
  });

  test("children past their own period stay deleted, and the page says how many", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:undrop": {
        json: undropped("sch_sales", "schema", "main.sales", 0, 2),
      },
    });
    await row(page, "main.sales").getByRole("button", { name: "Undrop" }).click();
    await expect(page.getByRole("status").filter({ hasText: "is back" })).toContainText(
      "2 objects dropped with it were past their keeping period and stay deleted.",
    );
  });

  test("UNDROP ... AS: a reused name opens the new-name dialog, which sends as_name", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "conflict"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    const dialog = page.getByRole("dialog", { name: "Undrop under a new name" });
    await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("Something else is called main.scratch.tmp now.");
    const field = dialog.getByLabel("New name");
    await expect(field).toHaveValue("tmp");
    // The old name or an empty one cannot be sent.
    await expect(dialog.getByRole("button", { name: "Undrop" })).toBeDisabled();
    await field.fill("");
    await expect(dialog.getByRole("button", { name: "Undrop" })).toBeDisabled();

    const asked: unknown[] = [];
    await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop", async (route) => {
      asked.push(route.request().postDataJSON());
      await route.fulfill({ json: undropped("tbl_tmp", "table", "main.scratch.tmp_old") });
    });
    await field.fill("tmp_old");
    await dialog.getByRole("button", { name: "Undrop" }).click();
    await expect(dialog).toBeHidden();
    expect(asked).toEqual([{ as_name: "tmp_old" }]);
    await expect(page.getByRole("status").filter({ hasText: "is back" }).getByRole("link")).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/scratch/tmp_old",
    );
  });

  test("the new-name dialog cancels without a second call", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "conflict"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    const dialog = page.getByRole("dialog", { name: "Undrop under a new name" });
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toBeHidden();
    expect(stubs.sent.filter((s) => s.path.endsWith(":undrop"))).toHaveLength(1);
    // Asking again opens it again.
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(dialog).toBeVisible();
  });

  test("past purge_after: a 404 says it can no longer come back and reads the list again", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(404, "not_found"),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Past its keeping period: it can no longer come back.",
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("a table whose schema is still deleted says to undrop the schema first (409 not_ready)", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(409, "not_ready"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(page.getByRole("dialog")).toBeHidden();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "Its schema or catalog is still deleted. Undrop that first.",
    );
  });

  test("a 403 (no create right in the parent) says who to ask", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:undrop": refusal(403, "permission_denied"),
    });
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Undrop" }).click();
    await expect(row(page, "main.scratch.tmp").getByRole("alert")).toHaveText(
      "You may not create this in its schema or catalog. Ask its owner or a workspace admin.",
    );
  });

  const purged = (id: string, kind: string, purged_rows: number, purged_bytes: number) => ({
    status: 202,
    json: { id, kind, purged_rows, purged_bytes },
  });

  test("PURGE one: Delete now asks first with what goes, then purges by id", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge": purged("tbl_tmp", "table", 1, 512),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Delete now" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete main.scratch.tmp for good?" });
    await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog).toContainText("This deletes 1 item for good. Its stored table data: 512 bytes.");
    await expect(dialog).toContainText("It cannot be brought back");
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge"))).toHaveLength(0);
    await dialog.getByRole("button", { name: "Delete for good" }).click();
    await expect(dialog).toBeHidden();
    expect(stubs.sent.filter((s) => s.path.endsWith(":purge")).map((s) => s.path)).toEqual([
      "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge",
    ]);
    await expect(page.getByRole("status").filter({ hasText: "for good" })).toHaveText(
      /main\.scratch\.tmp is deleted for good\.\s*The storage it used \(512 bytes\) is freed in the background\./,
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("a schema's purge counts everything in the trash under it", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:purge": purged("sch_sales", "schema", 2, 2048),
    });
    await row(page, "main.sales").getByRole("button", { name: "Delete now" }).click();
    const dialog = page.getByRole("dialog", { name: "Delete main.sales for good?" });
    await expect(dialog).toContainText("This deletes 2 items for good. Its stored table data: 2 KiB.");
    await expect(dialog).toContainText("neither can anything deleted from it, then or before");
    await dialog.getByRole("button", { name: "Delete for good" }).click();
    await expect(page.getByRole("status").filter({ hasText: "for good" })).toContainText(
      "main.sales is deleted for good: 2 items.",
    );
  });

  for (const [why, answer, text] of [
    [
      "409 past the safety stop",
      refusal(409, "conflict", "KRISHIV_PURGE_TOO_LARGE"),
      /^This is too much to delete at once/,
    ],
    ["403 for files", refusal(403, "permission_denied"), /^Only a workspace admin can delete this now/],
  ] as const) {
    test(`a refused purge (${why}) says why on the row, which stays`, async ({ page }) => {
      await open(page, "/w/acme/catalog/__deleted", {
        "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
        "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/schemas/sch_sales:purge": answer,
      });
      await row(page, "main.sales").getByRole("button", { name: "Delete now" }).click();
      await page.getByRole("button", { name: "Delete for good" }).click();
      await expect(page.getByRole("dialog")).toBeHidden();
      await expect(row(page, "main.sales").getByRole("alert")).toHaveText(text);
      await expect(page.getByRole("status").filter({ hasText: "for good" })).toHaveCount(0);
    });
  }

  test("a purge of a row no longer in the trash (404) says so and reads the list again", async ({ page }) => {
    const stubs = await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: DROPPED },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/tbl_tmp:purge": refusal(404, "not_found"),
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path.endsWith("/dropped")).length;
    const before = reads();
    await row(page, "main.scratch.tmp").getByRole("button", { name: "Delete now" }).click();
    await page.getByRole("button", { name: "Delete for good" }).click();
    await expect(page.getByRole("status").filter({ hasText: "no longer here" })).toContainText(
      "main.scratch.tmp is no longer here: it was deleted for good or brought back.",
    );
    await expect.poll(reads).toBeGreaterThan(before);
  });

  test("empty: says what the page is for", async ({ page }) => {
    await open(page, "/w/acme/catalog/__deleted", {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/dropped": { json: { items: [] } },
    });
    await expect(page.getByText("Nothing deleted")).toBeVisible();
  });

  test.fixme("the undropped schema's table page lists its grants as before the drop", () => {});
});
