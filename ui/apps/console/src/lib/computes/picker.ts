// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame's compute picker: which of the computes the person may `USE` is the current one. The choice is kept per
// workspace in the browser (prefs.ts); the SQL editor (UI-C) starts it on the first query.
import type { Compute } from "./model.ts";

/**
 * The current compute: the stored choice while it is still usable, else the workspace's default (the
 * `compute.default` setting, a compute id) while it is usable, else the one named `default`
 * (every workspace has one), else the first running one, else the first; null with no usable compute. A person's
 * own choice wins over the workspace's: the setting picks for those who have not chosen. While the setting is
 * still loading (`workspaceDefault` undefined) only a usable stored choice is taken, else null: no fallback is
 * picked, and so none is run on, before the default is known. A single usable compute is the current one at once.
 */
export function pickCompute<C extends Pick<Compute, "id" | "name" | "state">>(
  usable: readonly C[],
  stored: string | null,
  workspaceDefault: string | null | undefined,
): C | null {
  if (usable.length === 1) return usable[0] ?? null;
  return (
    usable.find((c) => c.name === stored) ??
    (workspaceDefault === undefined
      ? null
      : (usable.find((c) => c.id === workspaceDefault) ??
        usable.find((c) => c.name === "default") ??
        usable.find((c) => c.state === "running") ??
        usable[0] ??
        null))
  );
}
