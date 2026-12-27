// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Names in the Catalog's addresses. Apart from `objects.ts`, so the frame of every page loads no API calls for them.

/**
 * The console's own pages under `/w/{ws}/catalog/` start with this (`__deleted`, `__new-table`): the catalog reserves
 * `__` at every level, so no name a person can create is taken.
 */
export const PAGE_PREFIX = "__";

/**
 * The address segments after `/catalog/` as a dotted name for the lookup, each part quoted as SQL quotes it;
 * undefined for the explorer's root, a console page (`__...`) or more than three parts.
 */
export function addressName(segments: readonly string[]): string | undefined {
  if (segments.length === 0 || segments.length > 3) return undefined;
  if ((segments[0] ?? "").startsWith(PAGE_PREFIX)) return undefined;
  if (segments.some((s) => s === "")) return undefined;
  return segments.map((s) => (/^[A-Za-z_][A-Za-z0-9_]*$/.test(s) ? s : "`" + s.replaceAll("`", "``") + "`")).join(".");
}

/**
 * The name parts in a page's address, `/w/{ws}/catalog/{part}[/{part}…]`, each decoded on its own: a name may hold a
 * `/` (`%2F`), which the router's rest parameter decodes before anyone can split it. The Files page writes a volume's
 * name the same way under `/files/`.
 */
export function addressParts(pathname: string, under: "catalog" | "files" = "catalog"): string[] {
  const [, at, rest = ""] = /\/w\/[^/]+\/(catalog|files)\/(.*)$/.exec(pathname) ?? [];
  if (at !== under) return [""];
  try {
    return rest.split("/").map(decodeURIComponent);
  } catch {
    return [];
  }
}

/** The address of an object's page from its name parts (each one URL-encoded, never joined with dots). */
export function addressOf(ws: string, ...parts: string[]): string {
  return `/w/${encodeURIComponent(ws)}/catalog/${parts.map(encodeURIComponent).join("/")}`;
}
