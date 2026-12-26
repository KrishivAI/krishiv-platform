// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The compute select of the job form. The value is the definition's text (`auto`, `shared:<name>`, `job:<size>`).
import type { Compute, ComputeSize } from "#lib/computes/model.ts";

export type ComputeChoices = {
  shared: { value: string; name: string }[];
  sizes: { value: string; name: string }[];
  /** The saved value when the lists do not have it (a compute of another person, a size no longer offered). */
  other: string | null;
};

const byName = (a: { name: string }, b: { name: string }) => a.name.localeCompare(b.name, "en", { numeric: true });

/** What can be chosen, with `current` always among it, so opening the form never changes a saved compute. */
export function computeChoices(
  computes: readonly Pick<Compute, "name">[],
  sizes: readonly Pick<ComputeSize, "name" | "available">[],
  current: string,
): ComputeChoices {
  const shared = computes.map(({ name }) => ({ value: `shared:${name}`, name })).sort(byName);
  // Sizes keep the server's order: small to large.
  const offered = sizes.filter((s) => s.available).map(({ name }) => ({ value: `job:${name}`, name }));
  const known = current === "auto" || [...shared, ...offered].some((c) => c.value === current);
  return { shared, sizes: offered, other: known ? null : current };
}
