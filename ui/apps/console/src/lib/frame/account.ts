// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the user menu and the palette do for the person: the theme and signing out. Apart from the frame, so a page does
// not load it before somebody opens one of the two.
import type { QueryClient } from "@tanstack/svelte-query";
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { frameKeys as keys } from "#lib/frame-query.ts";
import * as user from "#lib/i18n/gen/usermenu.ts";
import { applyTheme, asTheme, type Theme } from "#lib/theme.ts";

export function themeLabel(t: Theme): string {
  switch (t) {
    case "light":
      return user.themeLight();
    case "dark":
      return user.themeDark();
    default:
      return user.themeSystem();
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
 * Asks about unsaved work, signs out, then loads the sign-in page from the server, so nothing of the session stays in
 * this tab's memory. It leaves only once the server ended the session (or answers `401`: there was none); a failed call
 * keeps the page and tells `failed` the error, for the frame to say the session is still open.
 */
export async function signOut(
  client: QueryClient,
  everywhere: boolean,
  failed: (error: Error | undefined) => void,
): Promise<void> {
  failed(undefined);
  let leave: () => void;
  try {
    // Loaded by the sign-out alone: every page lists what the menu and the palette load at once.
    const [{ maySignOut, whileStill }, { leaveSession }] = await Promise.all([
      import("#lib/unsaved.ts"),
      import("#lib/session-over.ts"),
    ]);
    leave = leaveSession;
    if (!maySignOut()) return;
    await whileStill(async () => {
      try {
        if (everywhere) await api.POST("/api/v1/me/sessions:revoke-all");
        else await api.POST("/api/v1/auth/sign-out");
      } catch (e) {
        if (!(e instanceof ApiError && e.status === 401)) throw e;
      }
    });
  } catch (e) {
    failed(e instanceof Error ? e : new Error(String(e)));
    return;
  }
  client.clear();
  leave();
}
