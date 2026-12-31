// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the user menu and the palette do for the person: the theme and signing out. Apart from the frame, so a page does
// not load it before somebody opens one of the two.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import * as m from "#lib/i18n/gen/frame.ts";
import { consolePath } from "#lib/nav.ts";
import { tellSessionEnded } from "#lib/session-end.ts";
import { applyTheme, asTheme, type Theme } from "#lib/theme.ts";

export function themeLabel(t: Theme): string {
  switch (t) {
    case "light":
      return m.themeLight();
    case "dark":
      return m.themeDark();
    default:
      return m.themeSystem();
  }
}

/** Shows a theme and saves it as the person's. */
export async function setTheme(client: QueryClient, next: Theme): Promise<void> {
  const me = client.getQueryData<components["schemas"]["Me"]>(keys.me());
  const theme = asTheme(me?.theme);
  if (me === undefined || next === theme) return;
  applyTheme(next);
  try {
    const updated = body(
      await api.PATCH("/api/v1/me", { params: { header: ifMatch(me.version) }, body: { theme: next } }),
    );
    client.setQueryData(keys.me(), updated);
  } catch {
    // Not saved (a conflict, the server down): the page keeps the old theme, as the server has it.
    applyTheme(theme);
    void client.invalidateQueries({ queryKey: keys.me() });
  }
}

/**
 * Signs out, then loads the sign-in page from the server, so nothing of the session stays in this tab's memory. It
 * leaves only once the server ended the session (or answers `401`: there was none); a failed call keeps the page and
 * tells `failed` the error, for the frame to say the session is still open. This browser's other tabs are told, and
 * leave too.
 */
export async function signOut(
  client: QueryClient,
  everywhere: boolean,
  failed: (error: Error | undefined) => void,
): Promise<void> {
  failed(undefined);
  try {
    if (everywhere) await api.POST("/api/v1/me/sessions:revoke-all");
    else await api.POST("/api/v1/auth/sign-out");
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 401)) {
      failed(e instanceof Error ? e : new Error(String(e)));
      return;
    }
  }
  client.clear();
  tellSessionEnded();
  location.assign(consolePath("/login"));
}
