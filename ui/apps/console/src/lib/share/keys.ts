// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The query keys only sharing uses, in the shapes of `keys` (#lib/query.ts). They are apart from it because every page
// loads that file.
export const shareKeys = {
  /** The Share dialog's picker: the workspace's own people, not the organization's. */
  search: (ws: string, q: string) => ["w", ws, "principal_search", "here", q] as const,
  /** Shared with me and Shared by me: a grant given or removed changes them. */
  shared: (ws: string, direction: string, kind: string) => ["w", ws, "grant", "~shared", direction, kind] as const,
  /** The parents a person cannot open: a grant on one of them changes it. */
  missing: (ws: string, object: string, grantee: string) => ["w", ws, "grant", "~missing", object, grantee] as const,
  /** The schema and catalog that hold a name, with their ids. */
  parents: (ws: string, name: string) => ["w", ws, "share_parents", name] as const,
  /** Result shares: the lists, one share, and its rows. */
  results: (ws: string) => ["w", ws, "result_share"] as const,
  resultList: (ws: string, direction: string) => ["w", ws, "result_share", "~list", direction] as const,
  result: (ws: string, share: string) => ["w", ws, "result_share", share] as const,
  resultRows: (ws: string, share: string) => ["w", ws, "result_share", share, "rows"] as const,
};
