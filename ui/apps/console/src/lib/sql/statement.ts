// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// A statement's state without the editor's messages, so the statement calls (and the Queries pages that use them)
// do not load the SQL editor's catalog (U5 budget).
import type { components } from "#lib/api/schema.gen.ts";

type StatementState = components["schemas"]["StatementState"];

/** Whether a statement has stopped: succeeded, failed or cancelled. */
export function isTerminal(state: StatementState | undefined): boolean {
  return state === "succeeded" || state === "failed" || state === "cancelled";
}
