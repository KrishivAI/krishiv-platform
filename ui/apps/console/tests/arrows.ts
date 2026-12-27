// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How many arrows a list to choose from shows: an icon beside it in its wrapper, and the one the field draws itself.
// It must be one. With none the list looks like a text field.
import type { Locator } from "@playwright/test";

export const arrowsOf = (select: Locator): Promise<number> =>
  select.evaluate((field) => {
    const icons = field.parentElement?.querySelectorAll(":scope > svg").length ?? 0;
    return icons + (getComputedStyle(field).backgroundImage.includes("gradient") ? 1 : 0);
  });
