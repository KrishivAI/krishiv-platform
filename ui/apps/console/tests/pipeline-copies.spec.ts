// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A person's own copy of a pipeline to test a change: making it, its page, keeping it longer, and its end.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { NOW, stubApi, type Overrides } from "./stubs";
import { BUILT, COPY, DIFF, FAILED, PIPELINES, PRIYAS_COPY } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

const SOURCE = "/w/acme/pipelines/pl_orders";
const PAGE = "/w/acme/pipelines/pl_copy";
const ONE = `${PIPELINES}/pl_copy`;
const MAKE = `POST ${PIPELINES}/pl_orders:copy`;
const OPERATION = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/operations/op_1";

/** Priya's copy only: the person signed in has none yet. */
const NO_COPY: Overrides = { [`GET ${PIPELINES}/pl_orders/copies`]: { json: { items: [PRIYAS_COPY] } } };
/** The copy before its first deploy. */
const NOT_BUILT = { ...COPY, state: undefined };
const UNBUILT: Overrides = {
  [`GET ${ONE}`]: { json: NOT_BUILT },
  [`GET ${ONE}/updates`]: { json: { items: [] } },
};
const making = (state: string, extra: object = {}) => ({
  id: "op_1",
  kind: "pipeline.copy",
  state,
  target: { id: "pl_copy", type: "pipeline" },
  created_at: NOW,
  ...extra,
});

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const refusal = (status: number, errorClass: string, message: string, details: unknown = {}) => ({
  status,
  json: { error: { code: "refused", class: errorClass, message, details, support_id: "stub-1" } },
});

const menu = async (page: Page, name: string, item: string) => {
  await page
    .getByRole("main")
    .getByRole("button", { name: `More actions: ${name}`, exact: true })
    .click();
  await page.getByRole("menuitem", { name: item, exact: true }).click();
};
const sentBody = (stubs: Awaited<ReturnType<typeof open>>, end: string) =>
  stubs.sent
    .filter((s) => s.request.method() === "POST" && s.request.url().endsWith(end))
    .map((s) => s.request.postDataJSON());

test.describe("on the pipeline", () => {
  test("lists the copies and opens one's own", async ({ page }) => {
    await open(page, SOURCE);
    const list = page.getByRole("list", { name: "Copies of this pipeline" });
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await expect(list).toContainText("2 tables differ. Deleted on December 12");
    await expect(list.getByRole("link", { name: "orders_daily, Priya Shah" })).toBeVisible();
    await menu(page, "orders_daily", "Open your copy");
    await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
    await expect(page.getByRole("heading", { level: 1, name: "orders_daily, Asha Rao" })).toBeVisible();
  });

  test("has no part for copies when there is none", async ({ page }) => {
    await open(page, SOURCE, { [`GET ${PIPELINES}/pl_orders/copies`]: { json: { items: [] } } });
    await expect(page.getByRole("heading", { name: "Last updates" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Copies for a test" })).toHaveCount(0);
  });

  test("makes a copy of chosen tables with a part of the rows", async ({ page }) => {
    const stubs = await open(page, SOURCE, {
      ...NO_COPY,
      ...UNBUILT,
      [MAKE]: { status: 202, json: making("running") },
      [`GET ${OPERATION}`]: { json: making("running") },
    });
    await menu(page, "orders_daily", "Copy to test a change");
    const dialog = page.getByRole("dialog", { name: "Copy to test a change" });
    await dialog.getByRole("radio", { name: "Tables that I choose" }).check();
    await expect(dialog.getByRole("checkbox")).toHaveCount(2);
    await dialog.getByRole("button", { name: "Make the copy" }).click();
    await expect(dialog.getByText("Choose at least one table.")).toBeVisible();
    await expect(dialog.getByRole("checkbox").first()).toBeFocused();
    expect(sentBody(stubs, ":copy")).toEqual([]);

    await dialog.getByRole("checkbox", { name: "main.sales.orders_by_day" }).check();
    await dialog.getByRole("combobox", { name: "Rows to read" }).selectOption({ label: "10% of the rows" });
    expect((await new AxeBuilder({ page }).include("dialog[open]").analyze()).violations).toEqual([]);
    await dialog.getByRole("button", { name: "Make the copy" }).click();
    await expect(page).toHaveURL(new RegExp(`${PAGE}\\?making=op_1$`));
    await expect(page.getByRole("heading", { name: "Making your copy" })).toBeVisible();
    expect(sentBody(stubs, ":copy")).toEqual([
      { isolate: "per-user", select: ["main.sales.orders_by_day"], sample: 10 },
    ]);
  });

  test("says why it cannot be copied, and keeps what was chosen", async ({ page }) => {
    await open(page, SOURCE, {
      ...NO_COPY,
      [MAKE]: refusal(409, "KRISHIV_PIPELINE_NOT_COPYABLE", "It cannot be copied.", {
        problems: [{ message: "orders_raw reads from a connection" }],
      }),
    });
    await menu(page, "orders_daily", "Copy to test a change");
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("radio", { name: "All tables" }).check();
    await dialog.getByRole("button", { name: "Make the copy" }).click();
    await expect(dialog.getByRole("heading", { name: "orders_daily cannot be copied" })).toBeVisible();
    await expect(dialog.getByText("orders_raw reads from a connection")).toBeVisible();
    await expect(dialog.getByRole("radio", { name: "All tables" })).toBeChecked();
  });
});

test.describe("while it is made", () => {
  test("shows the copy once it is built", async ({ page }) => {
    let built = false;
    await open(page, `${PAGE}?making=op_1`, {
      [`GET ${OPERATION}`]: { json: () => making(built ? "succeeded" : "running") },
      [`GET ${ONE}`]: { json: () => (built ? COPY : NOT_BUILT) },
      [`GET ${ONE}/updates`]: { json: () => ({ items: built ? [BUILT] : [] }) },
    });
    await expect(page.getByRole("heading", { name: "Making your copy" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Update now" })).toHaveCount(0);
    built = true;
    await expect(page.getByRole("heading", { name: "What differs from the live one" })).toBeVisible();
    await expect(page.getByText("Query changed, 3 columns differ")).toBeVisible();
  });

  test("names what stopped it and tries again", async ({ page }) => {
    let tries = 0;
    const stubs = await open(page, `${PAGE}?making=op_1`, {
      ...UNBUILT,
      [`GET ${OPERATION}`]: {
        json: () =>
          tries > 0
            ? making("running")
            : making("failed", {
                finished_at: NOW,
                error: { code: "refused", message: "The files have an error.", support_id: "stub-9" },
              }),
      },
      [MAKE]: {
        status: 202,
        json: () => {
          tries++;
          return { ...making("running"), id: "op_2" };
        },
      },
      [`GET ${OPERATION.replace("op_1", "op_2")}`]: { json: { ...making("running"), id: "op_2" } },
    });
    await expect(page.getByRole("heading", { name: "Your copy was not made" })).toBeVisible();
    await expect(page.getByText("The files have an error.")).toBeVisible();
    await expect(page.getByText("The live pipeline is not touched.")).toBeVisible();
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(page.getByRole("heading", { name: "Making your copy" })).toBeVisible();
    await expect(page).toHaveURL(/making=op_2$/);
    expect(sentBody(stubs, ":copy")).toEqual([{ isolate: "per-user" }]);
  });

  test("another person's copy is not made again from here", async ({ page }) => {
    await open(page, `${PAGE}?making=op_1`, {
      [`GET ${ONE}`]: { json: { ...NOT_BUILT, owner: PRIYAS_COPY.owner } },
      [`GET ${ONE}/updates`]: { json: { items: [] } },
      [`GET ${OPERATION}`]: { json: making("failed", { finished_at: NOW }) },
    });
    await expect(page.getByRole("heading", { name: "This copy was not made" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  });

  test("a first update that failed can be run again", async ({ page }) => {
    const stubs = await open(page, PAGE, {
      [`GET ${ONE}/updates`]: { json: { items: [FAILED] } },
      [`GET ${ONE}/updates/run_3`]: { json: FAILED },
      [`POST ${ONE}:run`]: { status: 202, json: BUILT },
    });
    await expect(page.getByRole("heading", { name: "main.sales.orders_new could not be built" })).toBeVisible();
    await page.getByRole("button", { name: "Try again" }).click();
    await expect.poll(() => sentBody(stubs, "/pl_copy:run").length).toBe(1);
  });

  test("a copy with the live files says what to do next", async ({ page }) => {
    await open(page, PAGE, UNBUILT);
    await expect(page.getByRole("heading", { name: "Nothing is built yet" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Change" })).toHaveAttribute("href", `${PAGE}/edit`);
  });
});

test.describe("its page", () => {
  test("says how it differs, and opens one table", async ({ page }) => {
    await open(page, PAGE);
    await expect(page.getByText("Deleted on December 12 if it is not updated before")).toBeVisible();
    const list = page.getByRole("list", { name: "What differs from the live one" });
    await expect(list).toContainText("5 rows fewer");
    await expect(list).toContainText("Same query, but it reads main.sales.orders_raw");
    await expect(page.getByText("main.sales_asha_rao_1f3c", { exact: true })).toBeVisible();
    await expect(page.getByRole("link", { name: "orders_daily", exact: true }).first()).toHaveAttribute("href", SOURCE);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

    await list.getByRole("link", { name: "main.sales.orders_raw" }).click();
    await expect(page.getByRole("heading", { level: 1, name: "main.sales.orders_raw" })).toBeVisible();
    await expect(page.getByRole("list", { name: "Rows" })).toContainText("9,120");
    await expect(page.getByRole("list", { name: "Columns" })).toContainText("double, was decimal(10, 2)");
    await expect(page.getByRole("link", { name: "Query your copy" })).toHaveAttribute(
      "href",
      "/w/acme/sql?from=main.sales_asha_rao_1f3c.orders_raw",
    );
    await page.getByRole("link", { name: "Your copy" }).first().click();
    await expect(list).toBeVisible();
  });

  test("says when rows are not compared and when the live one moved on", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}/diff`]: {
        json: {
          ...DIFF,
          production_moved: true,
          sampled: { percent: 10 },
          datasets: DIFF.datasets.map((d) => ({ ...d, rows: undefined })),
        },
      },
    });
    await expect(page.getByText("The live pipeline changed since")).toBeVisible();
    await expect(page.getByText("This copy reads 10% of the rows, so rows are not compared.")).toBeVisible();
  });

  test("a comparison that is refused is said in the server's words", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}/diff`]: refusal(409, "KRISHIV_CONFLICT", "One of the two pipelines was deployed in the meantime."),
    });
    await expect(page.getByText("One of the two pipelines was deployed in the meantime.")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Your copy", exact: true })).toBeVisible();
  });

  test("is kept 14 more days", async ({ page }) => {
    let ends = COPY.copy?.expires_at;
    const now = () => ({ ...COPY, copy: { ...COPY.copy, expires_at: ends } });
    await open(page, PAGE, {
      [`GET ${ONE}`]: { json: now },
      [`POST ${ONE}:extend`]: {
        json: () => {
          ends = "2026-12-26T09:04:00Z";
          return now();
        },
      },
    });
    await page.getByRole("button", { name: "Keep 14 more days" }).click();
    await expect(page.getByText("Kept until December 26.")).toBeVisible();
    await expect(page.getByText("Deleted on December 26 if it is not updated before")).toBeVisible();
    await expect(page.getByRole("button", { name: "Keep 14 more days" })).toHaveCount(0);
  });

  test("cannot be kept past its ninetieth day", async ({ page }) => {
    const old = { ...COPY, created_at: "2026-09-13T09:04:00Z" };
    await open(page, PAGE, { [`GET ${ONE}`]: { json: old } });
    await expect(page.getByText("It is 90 days old then, so it cannot be kept longer")).toBeVisible();
    await expect(page.getByRole("button", { name: "Keep 14 more days" })).toHaveCount(0);
  });

  test("fits every width", async ({ page }) => {
    await open(page, PAGE);
    await fitsEverywhere(page, page.getByRole("main"));
  });
});

test.describe("its end", () => {
  test("is deleted after a question, and can be brought back", async ({ page }) => {
    const ended = { ...COPY, state: undefined, deleted_at: NOW };
    const overrides: Overrides = { [`GET ${ONE}`]: { json: COPY }, [`DELETE ${ONE}`]: { status: 204 } };
    const stubs = await open(page, PAGE, overrides);
    // The state after the deletion, and after the undeletion, is what the server would hold then.
    page.on("request", (r) => {
      if (r.method() === "DELETE") overrides[`GET ${ONE}`] = { json: ended };
      if (r.url().endsWith(":undelete")) overrides[`GET ${ONE}`] = { json: COPY };
    });
    overrides[`POST ${ONE}:undelete`] = { json: COPY };
    await menu(page, COPY.name, "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete your copy?" });
    await expect(dialog).toContainText("The live pipeline stays as it is.");
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog).toBeHidden();
    await expect(page.getByRole("heading", { name: "This copy has ended" })).toBeVisible();
    await expect(page.getByText("You can bring it back with its tables until December 5.")).toBeVisible();
    await page.getByRole("button", { name: "Bring it back" }).click();
    await expect(page.getByRole("heading", { name: "What differs from the live one" })).toBeVisible();
    expect(stubs.sent.filter((r) => r.method === "DELETE")).toHaveLength(1);
  });

  test("cannot be deleted while an update runs", async ({ page }) => {
    await open(page, PAGE, { [`DELETE ${ONE}`]: refusal(409, "KRISHIV_PIPELINE_RUN_ACTIVE", "An update runs.") });
    await menu(page, COPY.name, "Delete");
    const dialog = page.getByRole("dialog", { name: "Delete your copy?" });
    await dialog.getByRole("button", { name: "Delete" }).click();
    await expect(dialog.getByText("Stop the update or wait until it is done, then delete.")).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Delete" })).toHaveCount(0);
    await dialog.getByRole("button", { name: "Close" }).last().click();
    await expect(dialog).toHaveCount(0);
  });

  test("is gone for good after seven days", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}`]: { json: { ...COPY, state: undefined, deleted_at: "2026-11-20T09:00:00Z" } },
    });
    await expect(page.getByText("It and its tables are gone for good.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Bring it back" })).toHaveCount(0);
  });
});
