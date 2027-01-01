// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A table's health as the Health tab shows it. The server works out the score, the grade and each check; this file
// only orders them and picks the figures a check was made from.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { catalogKeys as keys } from "#lib/catalog/keys.ts";

export type TableHealth = components["schemas"]["TableHealth"];
export type HealthCheck = components["schemas"]["HealthCheck"];
type Kind = components["schemas"]["HealthCheckKind"];
type Cause = components["schemas"]["HealthUnknown"];

export const healthQuery = (ws: string, id: string) => ({
  queryKey: keys.health(ws, id),
  queryFn: async () => body(await api.GET("/api/v1/w/{ws}/tables/{id}/health", { params: { path: { ws, id } } })),
});

const ORDER = { critical: 0, warning: 1, unknown: 2 } as const;
type Reason = HealthCheck & { level: keyof typeof ORDER };

/** The checks to show, worst first and the unknown ones last; those that are fine are left out. */
export const reasons = (h: TableHealth): Reason[] =>
  h.checks
    .filter((c): c is Reason => c.level in ORDER)
    // Stable: the server's order within a level.
    .toSorted((a, b) => ORDER[a.level] - ORDER[b.level]);

export type Figure = "data_files" | "delete_files" | "total_bytes" | "snapshots" | "manifests";

const FIGURES: Record<Kind, readonly Figure[]> = {
  small_files: ["data_files", "delete_files", "total_bytes"],
  many_files: ["data_files"],
  delete_files: ["delete_files", "data_files"],
  snapshots: ["snapshots"],
  manifests: ["manifests"],
  // The answer carries no figure for it.
  orphan_files: [],
};

/** The figures behind a check, those that are known. */
export const figures = (h: TableHealth, check: Kind): { figure: Figure; value: number }[] =>
  (FIGURES[check] ?? []).flatMap((figure) => {
    const value = h[figure];
    return value == null ? [] : [{ figure, value }];
  });

/** Why there is no grade: the cause of the first check that could not be made. One that nothing measures yet is no
    reason. */
export const noGradeCause = (h: TableHealth): Cause | undefined =>
  h.checks.find((c) => c.level === "unknown" && c.cause !== "not_measured")?.cause ?? undefined;

/** A table without a commit that brought data: it has a score, and no snapshot to date it by. */
export const isEmpty = (h: TableHealth): boolean => h.score != null && h.snapshot_id == null;
