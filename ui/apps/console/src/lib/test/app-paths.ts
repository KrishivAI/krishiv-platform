// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// `$app/paths` for Vitest, which runs without SvelteKit's plugin: `resolve` drops route groups as the kit's does,
// with an empty base path (the console is served from the origin's root).
export function resolve(id: string): string {
  return id.replace(/\/\([^/)]+\)/g, "") || "/";
}
