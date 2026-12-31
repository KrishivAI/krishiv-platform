<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Details tab: what the catalog holds about the object that no other tab shows. A field this page has no name
     for keeps the API's own. -->
<script lang="ts">
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as d from "#lib/i18n/gen/object.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { withoutShown } from "./definition.ts";
  import { detailRows } from "./details.ts";
  import { withoutDefinition } from "./metricview.ts";
  import type { ObjectItem } from "./objects.ts";

  interface Props {
    object: ObjectItem;
    /** Whether the page shows the size its last commit measured: the catalog's is then left out. */
    measured: boolean;
    dateText: (iso: string) => string;
  }
  let { object, measured, dateText }: Props = $props();

  const NAMES: Record<string, () => string> = {
    format: d.detFormat,
    managed: d.detManaged,
    location: d.detLocation,
    size_bytes: d.detSize,
    stored_bytes: d.detStored,
    snapshots: d.detSnapshots,
    time_travel_days: d.detTimeTravel,
    kind: d.detVolumeKind,
    versions: d.detVersions,
    spec_version: d.detSpec,
    dimension_count: d.detDimensions,
    measure_count: d.detMeasures,
  };
  const named = (key: string) => (Object.hasOwn(NAMES, key) ? (NAMES[key]?.() ?? key) : key);

  const rows = $derived(
    detailRows(
      object.kind === "metric_view" ? withoutDefinition(object.details) : withoutShown(object.kind, object.details),
      (n) => dataBytes(n, locale()),
      (v) => (v ? d.yes() : d.no()),
    ).filter((row) => !measured || row.key !== "size_bytes"),
  );
</script>

<section class="k-panel">
  <dl class="k-panel-body">
    {#each rows as row (row.key)}<dt>{named(row.key)}</dt>
      <dd>{row.value}</dd>{/each}
    <dt>{m.factCreated()}</dt>
    <dd>{dateText(object.created_at)}</dd>
    <dt>{m.factUpdated()}</dt>
    <dd>{dateText(object.updated_at)}</dd>
  </dl>
</section>

<style>
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: var(--space-2) var(--space-4);
    margin: 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
