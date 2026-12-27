// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The word the catalog tree shows for an object's kind.
import * as m from "#lib/i18n/gen/sql.ts";

const WORDS = new Map<string, () => string>([
  ["table", m.kindTable],
  ["view", m.kindView],
  ["metric_view", m.kindMetricView],
  ["materialized_view", m.kindMaterializedView],
  ["streaming_table", m.kindStreamingTable],
  ["function", m.kindFunction],
  ["volume", m.kindVolume],
  ["registered_model", m.kindRegisteredModel],
  ["index", m.kindIndex],
  ["model", m.kindModel],
  ["mcp_service", m.kindMcpService],
  ["space", m.kindSpace],
  ["secret", m.kindSecret],
]);

/** A kind as a word; one this console does not know stays as the server wrote it. */
export const kindWord = (kind: string): string => WORDS.get(kind)?.() ?? kind;
