// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A new schedule starts in the person's own zone. The profile that names it can be read after the page is there.
import { untrack } from "svelte";
import { ownZone } from "#lib/zones.ts";

/** Keeps the schedules that still have the zone they started with in the person's own. Call it in a component. */
export function followOwnZone(triggers: () => { timeZone: string }[]): void {
  let zone = untrack(ownZone);
  $effect(() => {
    const own = ownZone();
    untrack(() => {
      for (const t of triggers()) if (t.timeZone === zone) t.timeZone = own;
      zone = own;
    });
  });
}
