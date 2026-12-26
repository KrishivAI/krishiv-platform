// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The cleanup settings' query keys, on their own so the catalog pages do not load them.
export const maintenanceKeys = {
  /** The cleanup settings of the workspace, or of one table. A table inherits, so both are under one root. */
  all: (ws: string) => ["w", ws, "maintenance"] as const,
  one: (ws: string, table?: string) => ["w", ws, "maintenance", table ?? ""] as const,
};
