<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The compute a dashboard runs on: a list whose entries say size, state and price, since opening the dashboard may
     start a stopped one. With one compute there is nothing to choose: its name, and a button when another is saved. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { boardCompute, boardRunsOn, sameCompute } from "#lib/computes/only.ts";
  import type { Compute } from "#lib/computes/model.ts";
  import OnlyCompute from "#lib/computes/OnlyCompute.svelte";
  import { computeOption } from "#lib/computes/option.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    stored,
    computes,
    set,
  }: {
    ws: string;
    /** As the dashboard stores it: null is the compute named `default`. */
    stored: string | null;
    /** The computes this person can use for a dashboard. */
    computes: readonly Compute[];
    set: (compute: string | null) => void;
  } = $props();

  const uid = $props.id();
  const sizes = createQuery(() => computeSizesQuery(ws));
  const text = (name: string, c: Compute | undefined) => computeOption(name, c, sizes.data?.items);
  /** The default one is the first entry, also when it is saved by its name. */
  const named = $derived(computes.filter((c) => boardCompute(c.name) !== null));
  const now = $derived(
    (stored && named.find((c) => sameCompute(c.name, stored))?.name) ?? boardCompute(stored ?? "default"),
  );
</script>

{#if computes.length === 1 && computes[0] !== undefined}
  {@const only = computes[0].name}
  {@const here = boardRunsOn(stored, only)}
  <OnlyCompute
    id="{uid}-compute"
    label={e.computeLabel()}
    text={here ? only : (stored ?? e.computeDefault())}
    move={here ? undefined : { name: only, onmove: () => set(boardCompute(only)) }}
  />
{:else}
  <div class="k-field">
    <label class="k-label" for="{uid}-compute">{e.computeLabel()}</label>
    <span class="k-select-wrap">
      <select
        class="k-select"
        id="{uid}-compute"
        value={now ?? ""}
        onchange={(event) => set(event.currentTarget.value || null)}
      >
        <option value="">
          {text(
            e.computeDefault(),
            computes.find((c) => boardCompute(c.name) === null),
          )}
        </option>
        <!-- One that is gone, or that this person cannot use, stays what is saved. -->
        {#if now && !named.some((c) => c.name === now)}<option value={now}>{now}</option>{/if}
        {#each named as c (c.name)}<option value={c.name}>{text(c.name, c)}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
{/if}
