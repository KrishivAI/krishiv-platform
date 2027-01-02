<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Which schema new tables go into: its catalog, then the schema. Both are names; only catalogs that Krishiv keeps
     take tables. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/livewizard.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { catalogsQuery, schemasQuery } from "./queries.ts";

  let {
    ws,
    catalog = $bindable(),
    schema = $bindable(),
    asked,
  }: {
    ws: string;
    catalog: string;
    schema: string;
    /** The form was sent once: what is missing is said from then on. */
    asked: boolean;
  } = $props();

  const catalogs = createInfiniteQuery(() => catalogsQuery(ws));
  const managed = $derived((catalogs.data?.pages ?? []).flatMap((p) => p.items).filter((c) => c.kind === "managed"));
  const chosen = $derived(managed.find((c) => c.name === catalog)?.id ?? "");
  const schemas = createInfiniteQuery(() => ({ ...schemasQuery(ws, chosen), enabled: chosen !== "" }));
  const inside = $derived(chosen === "" ? [] : (schemas.data?.pages ?? []).flatMap((p) => p.items));
</script>

<div class="k-form-row">
  <Field
    label={m.catalog()}
    hint={catalogs.isSuccess && managed.length === 0 && !catalogs.hasNextPage ? m.catalogNone() : undefined}
    error={asked && catalog === "" ? m.schemaNeed() : undefined}
  >
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={catalog} onchange={() => (schema = "")}>
          <option value="">{m.catalogChoose()}</option>
          {#each managed as c (c.id)}<option value={c.name}>{c.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  <Field
    label={m.schema()}
    help={m.schemaHelp()}
    hint={chosen !== "" && schemas.isSuccess && inside.length === 0 ? m.schemaNone() : undefined}
    error={asked && catalog !== "" && schema === "" ? m.schemaNeed() : undefined}
  >
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={schema} disabled={chosen === ""}>
          <option value="">{m.schemaChoose()}</option>
          {#each inside as s (s.id)}<option value={s.name}>{s.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
</div>
{#if catalogs.isError && !catalogs.isFetchNextPageError}
  <ErrorState error={catalogs.error} onRetry={() => catalogs.refetch()} />
{:else}
  <More list={catalogs} label={m.catalogMore()} />
{/if}
{#if chosen !== ""}
  {#if schemas.isError && !schemas.isFetchNextPageError}
    <ErrorState error={schemas.error} onRetry={() => schemas.refetch()} />
  {:else}
    <More list={schemas} label={m.schemaMore()} />
  {/if}
{/if}
