// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Every example page of a shared part (`src/parts/<part>`) opens without an error and fits every screen size, light and
// dark, with no axe finding. What a part does (presses, keys) is in its own `tests/parts/<part>.spec.ts`.
import { expect, test } from "@playwright/test";
import { readdirSync } from "node:fs";
import { fitsEverywhere } from "../widths";

const parts = readdirSync("src/parts", { withFileTypes: true })
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name);

for (const part of ["", ...parts])
  test(part ? `${part}: fits everywhere` : "the list names every part", async ({ page }) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => message.type() === "error" && errors.push(message.text()));
    await page.goto(`/${part}`);
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    if (!part) await expect(page.getByRole("listitem")).toHaveText(parts);
    await fitsEverywhere(page, page.locator("main"));
    expect(errors).toEqual([]);
  });
