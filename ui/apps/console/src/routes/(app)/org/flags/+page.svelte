<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Feature flags of the organization, `/org/flags`: each flag's state, its default and in how many places it is
     set, with a search over names and descriptions and a filter by state. A flag the server no longer declares is
     listed so an admin can remove it. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import {
    defaultOf,
    filterFlags,
    FLAG_EVENTS,
    flagsQuery,
    type StateFilter,
    stateOf,
    STATES,
    stateWord,
    valueWord,
  } from "#lib/flags/model.ts";
  import * as m from "#lib/i18n/gen/flags.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import "#lib/people/people.css";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const list = createQuery(() => flagsQuery());
  $effect(() => getLive()?.watch(FLAG_EVENTS));
  const id = $props.id();

  const all = $derived(list.data ?? []);
  let search = $state("");
  let chosen = $state<StateFilter>("all");
  const shown = $derived(filterFlags(all, search, chosen));
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} lead={list.data ? m.intro() : undefined} help={m.rulesHelp()} />

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" heading={2} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if all.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="code" heading={2} />
  {:else}
    <div class="p-filters">
      <div class="p-chips" role="group" aria-label={m.filterLabel()}>
        {#each STATES as s (s)}
          <button class="k-chip" aria-pressed={chosen === s} onclick={() => (chosen = s)}>
            {stateWord(s)} <span class="v">{filterFlags(all, "", s).length}</span>
          </button>
        {/each}
      </div>
      <div class="p-search">
        <label class="sr-only" for="{id}-q">{m.search()}</label>
        <input
          id="{id}-q"
          class="k-input"
          type="search"
          bind:value={search}
          placeholder={m.searchPlaceholder()}
          autocomplete="off"
          spellcheck="false"
        />
      </div>
    </div>
    {#if shown.length === 0}
      <Empty title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colFlag()}</th>
              <th>{m.description()}</th>
              <th>{m.colState()}</th>
              <th>{m.colDefault()}</th>
              <th>{m.colRules()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as f (f.key)}
              {@const state = stateOf(f)}
              {@const value = defaultOf(f)}
              <tr>
                <td class="lead" data-label={m.colFlag()}>
                  <a href={resolve("/(app)/org/flags/[flag]", { flag: f.key })}>{f.key}</a>
                </td>
                <td data-label={m.description()}>{f.description ?? ""}</td>
                <td data-label={m.colState()}>
                  <span class="k-badge {state === 'active' ? 'k-badge--ok' : 'k-badge--nodot'}">
                    {stateWord(state)}
                  </span>
                </td>
                <td data-label={m.colDefault()}>{value === null ? "" : valueWord(value)}</td>
                <td data-label={m.colRules()}>{f.rules.length > 0 ? m.ruleCount({ count: f.rules.length }) : ""}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</div>
