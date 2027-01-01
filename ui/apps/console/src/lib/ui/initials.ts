// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

/** The one or two letters in a person's circle: the first of their first two names. */
export const initialsOf = (name: string): string =>
  name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => ([...w][0] ?? "").toUpperCase())
    .join("");
