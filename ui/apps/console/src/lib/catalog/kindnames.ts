// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the console calls each kind of catalog object, and which of them a SELECT can read.
import * as m from "#lib/i18n/gen/kinds.ts";

const NAMES: Record<string, () => string> = {
  catalog: m.kindCatalog,
  schema: m.kindSchema,
  table: m.kindTable,
  view: m.kindView,
  metric_view: m.kindMetricView,
  materialized_view: m.kindMaterializedView,
  streaming_table: m.kindStreamingTable,
  function: m.kindFunction,
  volume: m.kindVolume,
  secret: m.kindSecret,
};

/** The kind in words. A kind this console does not know yet keeps its own name, without the underscores. */
export const kindName = (kind: string): string => NAMES[kind]?.() ?? kind.replaceAll("_", " ");

const QUERYABLE = new Set(["table", "view", "metric_view", "materialized_view", "streaming_table"]);
export const queryable = (kind: string): boolean => QUERYABLE.has(kind);
