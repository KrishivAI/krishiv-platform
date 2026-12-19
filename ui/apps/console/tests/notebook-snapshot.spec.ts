// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook's results snapshot: a reader sees whose results and from when, with a changed cell marked; a result of
// their own goes before it; an editor shares, updates and turns it off with their edit ticket after a dialog that says
// who will see it; a refused or failed call says so and leaves the shared results as they were.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page, type Route } from "@playwright/test";
import { createHash } from "node:crypto";
import { NB_FILE, NOTEBOOK, NOW, stubApi } from "./stubs";
import { fitsEverywhere } from "./widths";

type Json = Record<string, unknown>;
const hash = (text: string) => createHash("sha256").update(text, "utf8").digest("hex");
const [, SQL_SOURCE = "", PY_SOURCE = ""] = NOTEBOOK.cells.map((c) => c.source);
const stdout = (text: string) => ({ output_type: "stream", name: "stdout", text });

/** Cell 2 as it is now, cell 3 as an earlier version of it. */
const SNAPSHOT = {
  saved_by: { id: "usr_2", name: "Anil R" },
  saved_at: "2026-12-12T14:02:00Z",
  version: "v3",
  cells: [
    {
      cell_id: "q1",
      state: "done",
      source_hash: hash(SQL_SOURCE),
      outputs: [
        {
          output_type: "execute_result",
          data: {
            "application/vnd.dataresource+json": {
              schema: { fields: [{ name: "device_id" }] },
              data: [{ device_id: "d-17" }],
            },
          },
          metadata: { krishiv: { total_rows: 1 } },
        },
      ],
    },
    { cell_id: "py1", source_hash: hash("df = 1"), outputs: [stdout("shared 214\n")] },
  ],
};
/** The person's own stored output of cell 3. */
const OWN = {
  cell_id: "py1",
  execution: "x1",
  kernel: "krn_1",
  kernel_no: 1,
  exec_no: 1,
  seq: 1,
  source_hash: hash(PY_SOURCE),
  outputs: [stdout("mine 7\n")],
  object_version: "o1",
};

type Setup = {
  /** What a read answers; none is a 404. */
  snapshot: Json | undefined;
  own: Json[];
  /** Answers the next calls of this method with this status. */
  refuse: { method?: string; status: number };
  /** Holds the next read's answer, taken when it was asked, until this settles. */
  hold?: Promise<void>;
  calls: { method: string; auth: string | undefined }[];
};

async function open(page: Page, init: Partial<Setup> & { right?: "read" | "edit" } = {}): Promise<Setup> {
  const s: Setup = { snapshot: undefined, own: [], refuse: { status: 503 }, calls: [], ...init };
  const stubs = await stubApi(page);
  let n = 0;
  await page.route(
    (url) => url.pathname.endsWith("/notebook-tickets"),
    (route: Route) => {
      const { right } = JSON.parse(route.request().postData() ?? "{}") as { right: string };
      if (right !== "read" && init.right === "read")
        return route.fulfill({
          status: 403,
          json: { error: { code: "KRISHIV_FORBIDDEN", class: "forbidden", message: "no" } },
        });
      return route.fulfill({ json: { ticket: `${right}-${++n}`, right, expires_at: "2026-12-13T18:00:00Z" } });
    },
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}/outputs`,
    (route: Route) => route.fulfill({ json: { cells: s.own } }),
  );
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}:snapshot`,
    async (route: Route) => {
      const method = route.request().method();
      s.calls.push({ method, auth: (await route.request().allHeaders())["authorization"] });
      if (s.refuse.method === method)
        return route.fulfill({ status: s.refuse.status, json: { error: { code: "X", message: "refused" } } });
      if (method === "PUT") s.snapshot = { ...SNAPSHOT, saved_by: { id: "usr_1", name: "Asha K" }, saved_at: NOW };
      if (method === "DELETE") s.snapshot = undefined;
      if (method !== "GET") return route.fulfill({ status: 204 });
      const now = s.snapshot;
      const held = s.hold;
      s.hold = undefined;
      await held;
      return now
        ? route.fulfill({ json: now })
        : route.fulfill({ status: 404, json: { error: { code: "not_found", message: "no snapshot" } } });
    },
  );
  await page.goto(`/w/acme/notebooks/${NB_FILE}`);
  await stubs.settled();
  await expect(page.getByRole("heading", { level: 1, name: "late devices" })).toBeVisible();
  return s;
}

const banner = (page: Page) => page.getByRole("note").filter({ hasText: "Results from" });
const result = (page: Page, n: number) => page.getByRole("region", { name: `Result of cell ${n}` });
async function menu(page: Page, item: string) {
  await page.getByRole("button", { name: "More notebook actions" }).click();
  await page.getByRole("menuitem", { name: item }).click();
}
const confirm = (page: Page, action: string) =>
  page.getByRole("dialog").getByRole("button", { name: action, exact: true }).click();
const writes = (s: Setup) => s.calls.filter((c) => c.method !== "GET");

test("a reader sees whose results and from when, and which cell changed since", async ({ page }) => {
  const s = await open(page, { right: "read", snapshot: SNAPSHOT });
  await expect(banner(page)).toContainText(/Results from .*2026.*, saved by Anil R/);
  await expect(banner(page)).toContainText("It does not follow later runs");
  await expect(result(page, 2)).toContainText("d-17");
  await expect(result(page, 3)).toContainText("shared 214");
  // Only cell 3's source is another one.
  await expect(page.getByText("Results from an earlier version of this cell")).toHaveCount(1);
  await expect(result(page, 3)).toContainText("Results from an earlier version of this cell");
  expect(s.calls.map((c) => c.method)).toEqual(["GET"]);
  expect(s.calls[0]?.auth).toMatch(/^Bearer read-/);

  await page.getByRole("button", { name: "More notebook actions" }).click();
  await expect(page.getByRole("menuitem", { name: "Versions" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: /shar/i })).toHaveCount(0);
  await page.keyboard.press("Escape");

  const axe = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]).analyze();
  expect(axe.violations.map((v) => v.id)).toEqual([]);
});

test("a result of one's own goes before the snapshot's", async ({ page }) => {
  await open(page, { right: "read", snapshot: SNAPSHOT, own: [OWN] });
  await expect(result(page, 3)).toContainText("mine 7");
  await expect(page.getByText("shared 214")).toHaveCount(0);
  await expect(result(page, 2)).toContainText("d-17");
});

test("an editor shows and hides the snapshot", async ({ page }) => {
  await open(page, { snapshot: SNAPSHOT });
  await expect(banner(page)).toBeVisible();
  await expect(page.getByText("shared 214")).toHaveCount(0);
  await page.getByRole("button", { name: "Show the snapshot" }).click();
  await expect(result(page, 3)).toContainText("shared 214");
  await page.getByRole("button", { name: "Hide the snapshot" }).click();
  await expect(page.getByText("shared 214")).toHaveCount(0);
});

test("an editor shares their results, updates them and stops sharing", async ({ page }) => {
  const s = await open(page, { own: [OWN] });
  await expect(result(page, 3)).toContainText("mine 7");
  await expect(banner(page)).toHaveCount(0);

  await menu(page, "Share results");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("including people who cannot read the tables");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(writes(s)).toEqual([]);

  await menu(page, "Share results");
  await confirm(page, "Share results");
  await expect(page.getByText("Your results are shared.")).toBeVisible();
  await expect(banner(page)).toContainText("saved by Asha K");
  await expect(dialog).toHaveCount(0);

  await menu(page, "Update shared results");
  await expect(dialog).toContainText("This replaces the results Asha K saved on");
  await confirm(page, "Update shared results");
  await expect.poll(() => writes(s).length).toBe(2);
  await expect(dialog).toHaveCount(0);

  await menu(page, "Stop sharing results");
  await confirm(page, "Stop sharing results");
  await expect(page.getByText("The results are no longer shared.")).toBeVisible();
  await expect(banner(page)).toHaveCount(0);
  await expect(result(page, 3)).toContainText("mine 7");
  expect(writes(s).map((c) => c.method)).toEqual(["PUT", "PUT", "DELETE"]);
  for (const c of writes(s)) expect(c.auth).toMatch(/^Bearer edit-/);
});

test("a slow read that began before the sharing stopped does not bring the results back", async ({ page }) => {
  const s = await open(page, { own: [OWN], snapshot: SNAPSHOT });
  await expect(banner(page)).toContainText("saved by Anil R");
  // The update is stored, but the read after it fails: the page offers another one.
  s.refuse = { method: "GET", status: 503 };
  await menu(page, "Update shared results");
  await confirm(page, "Update shared results");
  const note = page.getByRole("status").filter({ hasText: "The shared results could not be read." });
  await expect(note).toBeVisible();

  s.refuse = { status: 503 };
  let release = (): void => undefined;
  s.hold = new Promise((resolve) => (release = resolve));
  const reads = s.calls.length;
  const answer = page.waitForResponse((r) => r.request().method() === "GET" && r.url().endsWith(":snapshot"));
  await note.getByRole("button", { name: "Try again" }).click();
  await expect.poll(() => s.calls.length).toBe(reads + 1);
  await menu(page, "Stop sharing results");
  await confirm(page, "Stop sharing results");
  await expect(page.getByText("The results are no longer shared.")).toBeVisible();

  release();
  await (await answer).finished();
  await page.waitForTimeout(300);
  await expect(banner(page)).toHaveCount(0);
  await expect(note).toHaveCount(0);
});

test("with no results of one's own there is nothing to share", async ({ page }) => {
  const s = await open(page);
  await menu(page, "Share results");
  await expect(page.getByText("You have no results to share. Run the cells first.")).toBeVisible();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(writes(s)).toEqual([]);
});

test("a refused or failed call says so and keeps the shared results", async ({ page }) => {
  const s = await open(page, { own: [OWN], refuse: { method: "PUT", status: 403 } });
  await expect(result(page, 3)).toContainText("mine 7");
  await menu(page, "Share results");
  await confirm(page, "Share results");
  await expect(page.getByText("You cannot share results here.")).toBeVisible();

  s.refuse.status = 503;
  await menu(page, "Share results");
  await confirm(page, "Share results");
  await expect(page.getByText("The results could not be shared.")).toBeVisible();

  s.refuse = { status: 503 };
  await menu(page, "Share results");
  await confirm(page, "Share results");
  await expect(banner(page)).toContainText("saved by Asha K");

  s.refuse.method = "PUT";
  await menu(page, "Update shared results");
  await confirm(page, "Update shared results");
  await expect(page.getByText("The shared results could not be updated.")).toBeVisible();
  await expect(banner(page)).toContainText("saved by Asha K");

  s.refuse.method = "DELETE";
  await menu(page, "Stop sharing results");
  await confirm(page, "Stop sharing results");
  await expect(page.getByText("The results are still shared.")).toBeVisible();
  await expect(banner(page)).toContainText("saved by Asha K");
});

test("results are not shared over edits that could not be saved", async ({ page }) => {
  const s = await open(page, { own: [OWN] });
  await expect(result(page, 3)).toContainText("mine 7");
  await page.route(
    (url) => url.pathname === `/k/notebooks/${NB_FILE}`,
    (route: Route) =>
      route.request().method() === "PUT"
        ? route.fulfill({ status: 503, json: { error: { code: "X", message: "down" } } })
        : route.fallback(),
  );
  await page.getByRole("textbox", { name: "Cell 1 text" }).click();
  await page.keyboard.insertText("x");
  await menu(page, "Share results");
  await confirm(page, "Share results");
  await expect(page.getByText("so the results were not shared")).toBeVisible({ timeout: 10_000 });
  expect(writes(s)).toEqual([]);
});

test("a snapshot that cannot be read says so and is asked again", async ({ page }) => {
  const s = await open(page, { right: "read", snapshot: { cells: "odd" } });
  const note = page.getByRole("status").filter({ hasText: "The shared results could not be read." });
  await expect(note).toBeVisible();
  s.snapshot = SNAPSHOT;
  await note.getByRole("button", { name: "Try again" }).click();
  await expect(result(page, 3)).toContainText("shared 214");
  await expect(note).toHaveCount(0);
});

test("the snapshot and its dialog fit every screen size, light and dark", async ({ page }) => {
  test.slow();
  await open(page, { own: [OWN], snapshot: SNAPSHOT });
  await page.getByRole("button", { name: "Show the snapshot" }).click();
  await expect(result(page, 2)).toContainText("d-17");
  await fitsEverywhere(page, banner(page));
  await fitsEverywhere(page, page.getByRole("list", { name: "Cells" }));
  await menu(page, "Update shared results");
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
});
