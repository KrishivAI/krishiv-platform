<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One compute of the workspace, or none, chosen in a form. The one that is set stays a choice when it is not in the
     list, or when the list did not load. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { toChoose } from "#lib/computes/choose.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/settings.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    label,
    hint,
    stored,
    chosen = $bindable(),
    theirs,
    error = "",
  }: {
    ws: string;
    label: string;
    hint: string;
    /** The id that is set; empty: none. */
    stored: string;
    chosen: string;
    /** What someone else set meanwhile, to be named beside the field. */
    theirs?: string | undefined;
    error?: string;
  } = $props();

  const id = $props.id();
  const computes = createQuery(() => computesQuery(ws));
  const items = $derived(computes.data?.items ?? []);
  const nameOf = (compute: string) =>
    compute === ""
      ? m.computeNone()
      : (items.find((c) => c.id === compute)?.name ?? (computes.data ? m.computeGone({ compute }) : compute));
  const other = $derived(stored !== "" && !items.some((c) => c.id === stored && toChoose(c)) ? stored : undefined);
</script>

<Field {label} {id} {hint} error={theirs === undefined ? error : m.stale({ value: nameOf(theirs) })}>
  {#snippet control(at)}
    <span class="k-select-wrap">
      <select class="k-select" {...at} bind:value={chosen}>
        <option value="">{m.computeNone()}</option>
        {#if other}<option value={other}>{nameOf(other)}</option>{/if}
        {#each items.filter(toChoose) as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  {/snippet}
</Field>
{#if computes.isError && !computes.data}
  <ErrorState error={computes.error} title={m.computesFailed()} onRetry={() => computes.refetch()} />
{/if}
