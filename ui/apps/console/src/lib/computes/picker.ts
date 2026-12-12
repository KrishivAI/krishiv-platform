// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The frame's compute picker: which of the computes the person may `USE` is the current one. The choice is kept per
// workspace in the browser (prefs.ts); the SQL editor (UI-C) starts it on the first query.
import type { Compute } from "./model.ts";

/**
 * The current compute: the stored choice while it is still usable, else the one named `default` (every workspace
 * has one), else the first running one, else the first; null with no usable compute.
 */
export function pickCompute<C extends Pick<Compute, "name" | "state">>(
  usable: readonly C[],
  stored: string | null,
): C | null {
  return (
    usable.find((c) => c.name === stored) ??
    usable.find((c) => c.name === "default") ??
    usable.find((c) => c.state === "running") ??
    usable[0] ??
    null
  );
}
