// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The two runs Compare runs shows: the one picked when none is chosen, and the pair in the address.
type Listed = { id: string; state: string };

/**
 * The run to compare `b` with when none is chosen: the last one before it that succeeded ("it worked yesterday"), else
 * the one just before it. `runs` is newest first; none when `b` is not among them or is the oldest.
 */
export function defaultOther(runs: readonly Listed[], b: string): string | undefined {
  const at = runs.findIndex((r) => r.id === b);
  if (at < 0) return undefined;
  const before = runs.slice(at + 1);
  return (before.find((r) => r.state === "succeeded") ?? before[0])?.id;
}

/** The address' search for a pair; a side that is not chosen is left out. */
export function pairSearch(a: string | undefined, b: string | undefined): string {
  const q = new URLSearchParams();
  if (a) q.set("a", a);
  if (b) q.set("b", b);
  const text = q.toString();
  return text ? `?${text}` : "";
}
