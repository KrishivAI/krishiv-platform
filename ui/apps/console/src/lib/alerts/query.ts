// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What an alert reads of a saved query. Apart from document.ts, which Home and the alert list load without it.
import { isRaw, text } from "./document.ts";

export type QueryParameter = { name: string; type: string; default: string | null };

/** What an alert needs of a saved query's document: its text, the compute it names and what it declares. */
export interface QueryText {
  title: string;
  sql: string;
  compute: string | null;
  parameters: QueryParameter[];
}

export function readQuery(document: unknown): QueryText {
  const d = isRaw(document) ? document : {};
  const declared = Array.isArray(d.parameters) ? d.parameters.filter(isRaw) : [];
  return {
    title: text(d.title),
    sql: text(d.sql),
    compute: text(d.compute) || null,
    parameters: declared
      .filter((p) => text(p.name) !== "")
      .map((p) => ({
        name: text(p.name),
        type: text(p.type),
        default: typeof p.default === "string" ? p.default : null,
      })),
  };
}
