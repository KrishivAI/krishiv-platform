<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The people a result is shared with: a search of the workspace's active members, and the ones chosen, which stay listed
     when the search changes. Persons only: a team or a service principal cannot be given somebody's rows. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { PICKER_LIMIT } from "#lib/access/model.ts";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/resultshare.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { shareKeys } from "./keys.ts";

  type Choice = components["schemas"]["PrincipalChoice"];
  let {
    ws,
    picked = $bindable(),
    error,
    field = $bindable(),
  }: { ws: string; picked: Choice[]; error: string; field?: HTMLInputElement | undefined } = $props();
  const id = $props.id();

  let q = $state("");
  let debounced = $state("");
  $effect(() => {
    const text = q.trim();
    const timer = setTimeout(() => (debounced = text), 150);
    return () => clearTimeout(timer);
  });

  const me = createQuery(() => meQuery());
  const search = createQuery(() => ({
    queryKey: shareKeys.search(ws, debounced),
    queryFn: async () =>
      body(await api.GET("/api/v1/w/{ws}/principals", { params: { path: { ws }, query: { q: debounced } } })).items,
    enabled: debounced !== "",
  }));
  const all = $derived(debounced === "" ? [] : (search.data ?? []));
  const found = $derived(all.filter((p) => p.kind === "person" && p.id !== me.data?.id));
  const choices = $derived([...picked.filter((p) => !found.some((f) => f.id === p.id)), ...found]);

  function toggle(p: Choice, on: boolean): void {
    picked = on ? [...picked, p] : picked.filter((x) => x.id !== p.id);
  }
</script>

<div class="k-field" class:k-field--error={error}>
  <label for="{id}-q">{m.peopleLabel()}</label>
  <input
    id="{id}-q"
    type="search"
    class="k-input"
    bind:this={field}
    bind:value={q}
    autocomplete="off"
    spellcheck="false"
    aria-invalid={error ? "true" : undefined}
    aria-describedby="{id}-h{error ? ` ${id}-e` : ''}"
  />
  <p class="help" id="{id}-h">{m.peopleHelp()}</p>
  {#if error}<p class="k-field-msg" id="{id}-e">{error}</p>{/if}
</div>
{#if search.isLoading}
  <Loading lines={2} />
{:else if search.isError && debounced !== ""}
  <ErrorState read error={search.error} onRetry={() => search.refetch()} />
{/if}
<p class="muted" role="status">
  {#if picked.length > 0}{m.peopleChosen({ n: String(picked.length) })}{/if}
  {#if debounced !== "" && search.isSuccess}
    {#if found.length === 0}{m.peopleNone({ ws })}{:else if all.length >= PICKER_LIMIT}{m.peopleMore()}{/if}
  {/if}
</p>
{#if choices.length > 0}
  <fieldset class="people">
    <legend class="k-label">{m.peopleFound()}</legend>
    {#each choices as p (p.id)}
      <label class="k-check">
        <input
          type="checkbox"
          checked={picked.some((x) => x.id === p.id)}
          onchange={(e) => toggle(p, e.currentTarget.checked)}
        />
        <span>{p.name} <span class="muted">{p.email}</span></span>
      </label>
    {/each}
  </fieldset>
{/if}

<style>
  .people {
    display: grid;
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
    max-height: 14rem;
    overflow: auto;
    overflow-wrap: anywhere;
  }
</style>
