// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The theme pin (UI1): System follows the device; Light and Dark set `data-theme`, which the tokens read. The
// person's choice is the server's (`PATCH /api/v1/me`), never browser storage.

export type Theme = "system" | "light" | "dark";
export const THEMES: readonly Theme[] = ["system", "light", "dark"];

/** A theme the server sent; an unknown value (TA4a.3) is shown as System. */
export function asTheme(value: string | undefined): Theme {
  return THEMES.find((t) => t === value) ?? "system";
}

export function applyTheme(theme: Theme): void {
  const root = document.documentElement;
  if (theme === "system") root.removeAttribute("data-theme");
  else root.setAttribute("data-theme", theme);
}

/** The next theme of the cycle, for the one-button pin on pages before sign-in. */
export function nextTheme(theme: Theme): Theme {
  return THEMES[(THEMES.indexOf(theme) + 1) % THEMES.length] ?? "system";
}
