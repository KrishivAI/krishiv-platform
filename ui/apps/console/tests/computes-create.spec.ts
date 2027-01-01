// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The window for a new compute.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES_CREATE_COMPUTE, COMPUTES, SIZES, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";
import { open } from "./computes-page";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const MAKER: Overrides = { [`GET ${WS}/me/capabilities`]: { json: CAPABILITIES_CREATE_COMPUTE } };
const TAKEN: Overrides = {
  [`POST ${WS}/computes`]: {
    status: 409,
    json: { error: { code: "KRISHIV_COMPUTE_NAME_TAKEN", message: "taken", support_id: "req_2" } },
  },
};
const form = (page: Page) => page.getByRole("dialog", { name: "New compute" });
const name = (page: Page) => form(page).getByLabel("Name", { exact: true });
const create = (page: Page) => form(page).getByRole("button", { name: "Create" });

test("create one with an idle stop: POST with an Idempotency-Key, then its details", async ({ page }) => {
  const created = { ...COMPUTES.items[2], id: "cmp-9", name: "reports-s", size: "XS", idle_timeout: 900 };
  const stubs = await open(page, "/w/acme/computes", {
    ...MAKER,
    [`POST ${WS}/computes`]: { status: 201, json: created },
  });
  await page.getByRole("button", { name: "New compute" }).click();
  await expect(page).toHaveURL(/\/computes\?new=1$/);
  await fitsEverywhere(page, form(page), { modal: true });
  // The safe defaults: the first size, 30 minutes.
  await expect(form(page).getByRole("radio", { name: /^XS\b/ })).toBeChecked();
  await expect(form(page).getByLabel("Stops when idle for")).toHaveValue("1800");
  await create(page).click();
  await expect(form(page).getByText("Enter a name.")).toBeVisible();
  await expect(name(page)).toBeFocused();
  await name(page).fill("reports-s");
  await form(page).getByLabel("Stops when idle for").selectOption({ label: "15 minutes" });
  await create(page).click();
  await expect(form(page)).toBeHidden();
  await expect(page).toHaveURL(/\/w\/acme\/computes\?open=reports-s$/);
  const post = stubs.sent.find((s) => s.method === "POST" && s.path === `${WS}/computes`);
  expect(post?.request.headers()["idempotency-key"]).toMatch(/^[0-9a-f-]{36}$/);
  expect(post?.request.postDataJSON()).toEqual({ name: "reports-s", size: "XS", kind: "shared", idle_timeout: 900 });
});

test("a taken name is said at the name until it changes, also when Enter sent the form from another field", async ({
  page,
}) => {
  await open(page, "/w/acme/computes?new=1", { ...MAKER, ...TAKEN });
  await name(page).fill("etl-m");
  await form(page).getByRole("radio", { name: /^S\b/ }).check();
  await page.keyboard.press("Enter");
  await expect(form(page).getByText("A compute with this name exists in this workspace.")).toBeVisible();
  await expect(name(page)).toHaveAttribute("aria-invalid", "true");
  await expect(name(page)).toBeFocused();
  await name(page).fill("etl-m2");
  await expect(form(page).getByText("A compute with this name exists in this workspace.")).toHaveCount(0);
});

test("any other refusal stands in the window, and what was typed stays", async ({ page }) => {
  await open(page, "/w/acme/computes?new=1", {
    ...MAKER,
    [`POST ${WS}/computes`]: {
      status: 409,
      json: { error: { code: "KRISHIV_QUOTA", message: "Ten computes are the most here.", support_id: "req_5" } },
    },
  });
  await name(page).fill("reports-s");
  await create(page).click();
  await expect(form(page).getByRole("alert")).toContainText("The compute was not created");
  await expect(name(page)).toHaveValue("reports-s");
});

test("Cancel and Escape close it, and its address opens it again", async ({ page }) => {
  await open(page, "/w/acme/computes", MAKER);
  for (const close of [
    () => form(page).getByRole("button", { name: "Cancel" }).click(),
    () => page.keyboard.press("Escape"),
  ]) {
    await page.getByRole("button", { name: "New compute" }).click();
    await expect(name(page)).toBeFocused();
    await close();
    await expect(form(page)).toHaveCount(0);
    await expect(page).toHaveURL(/\/computes$/);
  }
});

test("without CREATE COMPUTE the address opens no window", async ({ page }) => {
  await open(page, "/w/acme/computes?new=1");
  await expect(page.getByRole("main").getByRole("listitem")).toHaveCount(3);
  await expect(form(page)).toHaveCount(0);
});

test("the sizes are the admin's (sizes not available are absent)", async ({ page }) => {
  await open(page, "/w/acme/computes?new=1", {
    ...MAKER,
    [`GET ${WS}/compute-sizes`]: { json: { items: SIZES.items.map((s) => ({ ...s, available: s.name !== "M" })) } },
  });
  await expect(form(page).getByRole("radio")).toHaveCount(2);
  await expect(form(page).getByRole("radiogroup", { name: "Size" })).toContainText("4 cores, 16 GB");
});
