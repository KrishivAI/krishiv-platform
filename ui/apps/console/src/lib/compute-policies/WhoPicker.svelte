<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Who a new policy is for: the principal picker over the organization, for its people, teams and service
     principals. It finds active people only, at most 20 at a time. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { kindWord } from "#lib/access/members.ts";
  import { PICKER_LIMIT } from "#lib/access/model.ts";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/compute-policies.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let {
    ws,
    chosen = $bindable(),
    wrong,
  }: { ws: string; chosen: { id: string; name: string } | undefined; wrong?: string } = $props();

  const id = $props.id();
  const KINDS = ["person", "team", "service_principal"];
  let q = $state("");
  let debounced = $state("");
  $effect(() => {
    const value = q.trim();
    const timer = setTimeout(() => (debounced = value), 150);
    return () => clearTimeout(timer);
  });
  const search = createQuery(() => ({
    queryKey: keys.principalSearch(ws, debounced),
    queryFn: async () =>
      body(
        await api.GET("/api/v1/w/{ws}/principals", {
          params: { path: { ws }, query: { q: debounced, scope: "organization" } },
        }),
      ).items,
    enabled: debounced !== "",
  }));
  const choices = $derived(debounced === "" ? [] : (search.data ?? []).filter((p) => KINDS.includes(p.kind)));
  const found = $derived.by(() => {
    if (debounced === "" || !search.isSuccess) return "";
    if (choices.length === 0) return m.whoNone();
    const full = search.data.length >= PICKER_LIMIT;
    return full ? m.whoFoundMany({ count: choices.length }) : m.whoFound({ count: choices.length });
  });
</script>

<div class="k-field" class:k-field--error={wrong}>
  <label for="{id}-who">{m.whoLabel()}</label>
  <input
    id="{id}-who"
    class="k-input"
    type="search"
    bind:value={q}
    oninput={() => (chosen = undefined)}
    autocomplete="off"
    spellcheck="false"
    aria-invalid={wrong ? "true" : undefined}
    aria-describedby={wrong ? `${id}-who-h ${id}-who-e` : `${id}-who-h`}
  />
  <p class="help" id="{id}-who-h">{m.whoHelp()}</p>
  {#if wrong}<p class="k-field-msg" id="{id}-who-e">{wrong}</p>{/if}
</div>
{#if debounced !== "" && search.isPending}
  <Loading lines={1} />
{:else if debounced !== "" && search.isError}
  <ErrorState error={search.error} onRetry={() => search.refetch()} />
{/if}
<p class="muted" role="status">{found}</p>
{#if choices.length > 0}
  <fieldset>
    <legend>{m.whoChoices()}</legend>
    {#each choices as p (p.id)}
      <label class="k-check">
        <input
          type="radio"
          name="{id}-choice"
          value={p.id}
          checked={chosen?.id === p.id}
          onchange={() => (chosen = { id: p.id, name: p.name })}
        />
        <span>{p.name} <span class="muted">{p.email ?? kindWord(p.kind)}</span></span>
      </label>
    {/each}
  </fieldset>
{/if}
