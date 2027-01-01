// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pages of a metric view, a view and a function.
import { expect, test, type Page } from "@playwright/test";
import {
  METRIC_VIEW,
  METRIC_VIEW_PAGE,
  FUNCTION,
  FUNCTION_PAGE,
  FUNCTION_READ,
  VIEW,
  VIEW_PAGE,
  VIEW_READ,
  type Overrides,
} from "./stubs";
import { fitsEverywhere } from "./widths";
import { open, axe, tabs, tab, shownPart } from "./catalog-page";

test.describe("A metric view's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/sales_metrics";
  const READ = "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/mv_sales";
  const withSource = (source: unknown): Overrides => ({
    ...METRIC_VIEW_PAGE,
    [READ]: { json: { ...METRIC_VIEW, details: { ...METRIC_VIEW.details, source } } },
  });

  test("Definition: measures, dimensions, source, filter and YAML", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, METRIC_VIEW_PAGE);
    await expect(tabs(page)).toHaveText(["Overview", "Definition", /^Columns/, "Lineage", "Access", "Details"]);
    const panel = page.getByRole("region", { name: "Definition", exact: true });
    const measures = panel.getByRole("table", { name: "Measures" }).getByRole("row");
    await expect(measures).toHaveCount(3);
    await expect(measures.nth(1).getByRole("cell")).toHaveText([
      /Revenue\s*column revenue/,
      "sum(amount)",
      "decimal(22,2)",
    ]);
    await expect(measures.nth(2).getByRole("cell")).toHaveText(["order_count", "count(1)", "bigint"]);
    const dimensions = panel.getByRole("table", { name: "Dimensions" }).getByRole("row");
    await expect(dimensions.nth(1).getByRole("cell")).toHaveText([
      /Order month\s*column order_month/,
      "date_trunc('MONTH', order_date)",
      "timestamp",
    ]);
    await expect(panel.getByRole("link", { name: "main.sales.order" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/order",
    );
    await expect(panel.getByRole("region", { name: "Filter" })).toContainText("amount > 0");
    await expect(panel.getByRole("region", { name: "Where used" })).toHaveCount(0);
    await panel.getByRole("button", { name: "Help: Source" }).click();
    await expect(page.getByRole("dialog", { name: "Help: Source" })).toContainText(
      "you also need access to read its source",
    );
    await page.keyboard.press("Escape");
    await tab(page, "Overview").click();
    await expect(
      page.getByRole("region", { name: "Connected" }).getByRole("link", { name: "main.sales.order", exact: true }),
    ).toHaveAttribute("href", "/w/acme/catalog/main/sales/order");
    await tab(page, "Definition").click();
    await expect(panel.getByText("version: 1.1")).toBeHidden();
    await panel.getByText("Definition as YAML").click();
    await expect(panel.getByText("version: 1.1")).toBeVisible();
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Details leaves the definition to its own tab", async ({ page }) => {
    await open(page, `${PAGE}?tab=details`, METRIC_VIEW_PAGE);
    await expect(shownPart(page).locator("dt")).toHaveText([
      "Dimensions",
      "Measures",
      "Specification version",
      "Created",
      "Updated",
    ]);
  });

  test("a source the person may not see is its name, not a link", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, withSource({ type: "asset", text: "main.hr.salaries", objects: [] }));
    const source = page.getByRole("region", { name: "Source" });
    await expect(source).toContainText("main.hr.salaries");
    await expect(source.getByRole("link")).toHaveCount(0);
  });

  test("a query source shows its SQL as text, and links what it reads from", async ({ page }) => {
    const text = "SELECT * FROM main.sales.order WHERE note <> '<b>x</b>'";
    await open(
      page,
      `${PAGE}?tab=definition`,
      withSource({ type: "sql", text, objects: METRIC_VIEW.details.source.objects }),
    );
    const source = page.getByRole("region", { name: "Source" });
    await expect(source.locator("pre")).toHaveText(text);
    await expect(source.getByText("Reads from")).toBeVisible();
    await expect(source.getByRole("link")).toHaveText(["main.sales.order"]);
  });

  test("without READ: the counts and what is missing, no Columns tab and no empty tables", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, {
      ...METRIC_VIEW_PAGE,
      [READ]: {
        json: {
          ...METRIC_VIEW,
          columns: undefined,
          details: { spec_version: "1.1", dimension_count: 1, measure_count: 2 },
        },
      },
    });
    await expect(tabs(page)).toHaveText(["Overview", "Definition", "Lineage", "Access", "Details"]);
    const panel = shownPart(page);
    await expect(panel.getByRole("listitem")).toHaveText(["2 measures", "1 dimension"]);
    await expect(panel).toContainText("You need READ on this metric view to see its definition.");
    await expect(panel.getByRole("table")).toHaveCount(0);
    await axe(page);
  });
});

test.describe("A view's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/daily_totals";
  const region = (page: Page, name: string) => page.getByRole("region", { name, exact: true });

  test("Definition: the SQL of each dialect, Spark's first, and whose access it uses", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, VIEW_PAGE);
    await expect(tab(page, "Definition")).toHaveAttribute("aria-current", "page");
    const panel = shownPart(page);
    await expect(panel.getByRole("heading", { level: 2 })).toHaveText(["SQL for Spark", "SQL for duckdb"]);
    await expect(region(page, "SQL for Spark").locator("pre")).toHaveText(VIEW.details.dialects.spark);
    await expect(panel).toContainText("The owner's access");
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Copy takes the SQL as it is, and says so when the browser refuses", async ({ page }) => {
    await page.addInitScript(() => {
      const w = window as unknown as { copied: string[]; refuse: boolean };
      w.copied = [];
      w.refuse = false;
      Object.defineProperty(navigator, "clipboard", {
        value: {
          writeText: (text: string) =>
            w.refuse ? Promise.reject(new Error("refused")) : Promise.resolve(void w.copied.push(text)),
        },
      });
    });
    await open(page, `${PAGE}?tab=definition`, VIEW_PAGE);
    const sql = region(page, "SQL for Spark");
    await sql.getByRole("button", { name: "Copy SQL for Spark" }).click();
    await expect(sql.getByRole("status")).toHaveText("Copied.");
    expect(await page.evaluate(() => (window as unknown as { copied: string[] }).copied)).toEqual([
      VIEW.details.dialects.spark,
    ]);
    await page.evaluate(() => void ((window as unknown as { refuse: boolean }).refuse = true));
    await sql.getByRole("button", { name: "Copy SQL for Spark" }).click();
    await expect(sql.getByRole("alert")).toContainText("Select the text and copy it.");
  });

  test("Details leaves the definition to its own tab", async ({ page }) => {
    await open(page, `${PAGE}?tab=details`, VIEW_PAGE);
    await expect(shownPart(page).locator("dt")).toHaveText(["Owner", "You can", "Created", "Updated"]);
  });

  test("without READ: which access shows the SQL, and no code", async ({ page }) => {
    await open(page, `${PAGE}?tab=definition`, {
      ...VIEW_PAGE,
      [VIEW_READ]: { json: { ...VIEW, columns: undefined, details: { security: "definer" } } },
    });
    await expect(shownPart(page)).toContainText("You need READ on this view to see its SQL.");
    await expect(shownPart(page).locator("pre")).toHaveCount(0);
    await axe(page);
  });
});

test.describe("A function's page", () => {
  const PAGE = "/w/acme/catalog/main/sales/tax?tab=definition";
  const { language, security, signature } = FUNCTION.details;
  const withDetails = (details: unknown): Overrides => ({
    ...FUNCTION_PAGE,
    [FUNCTION_READ]: { json: { ...FUNCTION, details } },
  });

  test("Definition: what goes in, what comes out, and the code", async ({ page }) => {
    await open(page, PAGE, FUNCTION_PAGE);
    const panel = shownPart(page);
    const inputs = panel.getByRole("table", { name: "Inputs" }).getByRole("row");
    await expect(inputs).toHaveCount(2);
    await expect(inputs.nth(1).getByRole("cell")).toHaveText(["amount", "decimal(12,2)"]);
    await expect(panel.locator("dd").first()).toHaveText("SQL");
    await expect(panel).toContainText("The caller's access");
    await expect(page.getByRole("region", { name: "Code", exact: true }).locator("pre")).toHaveText("amount * 0.21");
    await axe(page);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("a person who may run it sees the inputs, and which access shows the code", async ({ page }) => {
    await open(page, PAGE, withDetails({ language, security, signature }));
    await expect(shownPart(page).getByRole("table", { name: "Inputs" })).toBeVisible();
    await expect(shownPart(page)).toContainText("You need MANAGE on this function to see its code.");
  });

  test("a person who may only see it is told which access shows the inputs", async ({ page }) => {
    await open(page, PAGE, withDetails({ language, security }));
    await expect(shownPart(page)).toContainText("You need RUN on this function to see its inputs.");
    await expect(shownPart(page).getByRole("table")).toHaveCount(0);
  });

  test("a signature in a shape the page does not know is shown whole", async ({ page }) => {
    const params = [{ name: "amount", type: "int", default: "1" }];
    await open(page, PAGE, withDetails({ language, security, signature: { params, returns: "int" } }));
    const shown = page.getByRole("region", { name: "Inputs", exact: true }).locator("pre");
    expect(JSON.parse((await shown.textContent()) ?? "")).toEqual({ params });
  });
});
