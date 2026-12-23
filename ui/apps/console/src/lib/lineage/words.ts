// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words for lineage's open values. One this release does not know is shown as the server sent it.
import * as m from "#lib/i18n/gen/lineage.ts";

const KINDS: Record<string, () => string> = {
  table: m.kindTable,
  view: m.kindView,
  metric_view: m.kindMetricView,
  materialized_view: m.kindMaterializedView,
  streaming_table: m.kindStreamingTable,
  model: m.kindModel,
  volume: m.kindVolume,
  outside: m.kindOutside,
  path: m.kindPath,
  job: m.kindJob,
  dashboard: m.kindDashboard,
};
const HOWS: Record<string, () => string> = {
  query: m.howQuery,
  pipeline: m.howPipeline,
  refresh: m.howRefresh,
  ingest: m.howIngest,
  sync: m.howSync,
  view: m.howView,
};
const FROM: Record<string, () => string> = {
  engine: m.sourceEngine,
  dbt: m.sourceDbt,
  pipeline: m.sourcePipeline,
  ingest: m.sourceIngest,
  view: m.sourceView,
  sync: m.sourceSync,
};

export const kindText = (kind: string): string => KINDS[kind]?.() ?? kind;
export const howText = (kind: string | undefined): string => (kind === undefined ? "" : (HOWS[kind]?.() ?? kind));
export const sourceText = (source: string): string => FROM[source]?.() ?? source;
