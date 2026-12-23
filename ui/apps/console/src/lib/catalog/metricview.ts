// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A metric view's definition, read from an object's untyped `details`. The server leaves out what the caller may not
// read, so anything missing or of another shape is left out here too, never guessed.
import type { CatalogColumn } from "./objects.ts";

/** A dimension or a measure. `column` is the name to query it by, set only where it differs from `name`. */
export type MetricField = { name: string; expr: string; type?: string; column?: string };
export type MetricSource = { query: boolean; text: string; objects: { id: string; full_name: string }[] };
export type MetricDefinition = {
  dimensions: MetricField[];
  measures: MetricField[];
  source?: MetricSource;
  filter?: string;
  yaml?: string;
};
type Details = Record<string, unknown> | undefined;

const record = (v: unknown): Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
const records = (v: unknown) => (Array.isArray(v) ? v.map(record) : []);
const text = (v: unknown): string | undefined => (typeof v === "string" && v !== "" ? v : undefined);
const count = (v: unknown): number => (typeof v === "number" ? v : 0);

/** The fields only a person with READ gets; the Definition tab shows them, so the Details tab does not. */
const DEFINITION = ["source", "filter", "dimensions", "measures", "yaml"];
export const withoutDefinition = (details: Details): Record<string, unknown> =>
  Object.fromEntries(Object.entries(details ?? {}).filter(([k]) => !DEFINITION.includes(k)));

export const fieldCounts = (details: Details) => ({
  dimensions: count(details?.dimension_count),
  measures: count(details?.measure_count),
});

/** The definition, or undefined for a person who sees the metric view and may not read it. */
export function metricDefinition(
  details: Details,
  columns: readonly CatalogColumn[] = [],
): MetricDefinition | undefined {
  if (!details || !DEFINITION.some((k) => k in details)) return undefined;
  const fields = (v: unknown, measure: boolean): MetricField[] =>
    records(v).flatMap((f) => {
      const name = text(f.name);
      if (name === undefined) return [];
      const column = columns.find((c) => c.field === name && (c.measure ?? false) === measure);
      return [
        {
          name,
          expr: text(f.expr) ?? "",
          ...(column ? { type: column.type } : {}),
          ...(column && column.name !== name ? { column: column.name } : {}),
        },
      ];
    });
  const source = record(details.source);
  const sourceText = text(source.text);
  const filter = text(details.filter);
  const yaml = text(details.yaml);
  return {
    dimensions: fields(details.dimensions, false),
    measures: fields(details.measures, true),
    ...(sourceText === undefined
      ? {}
      : {
          source: {
            query: source.type !== "asset",
            text: sourceText,
            objects: records(source.objects).flatMap((o) => {
              const [id, full_name] = [text(o.id), text(o.full_name)];
              return id !== undefined && full_name !== undefined ? [{ id, full_name }] : [];
            }),
          },
        }),
    ...(filter === undefined ? {} : { filter }),
    ...(yaml === undefined ? {} : { yaml }),
  };
}
