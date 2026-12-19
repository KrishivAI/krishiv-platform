<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Who answers for an agent: an active person or a team. Mounted with its form, so both lists are read only then. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/agents.ts";
  import { peopleQuery } from "#lib/people/state.ts";
  import { teamsQuery } from "#lib/teams/query.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    value = $bindable(""),
    error = "",
    help,
    select = $bindable(),
  }: {
    /** "person:<id>" or "team:<id>"; empty until one is picked. */
    value?: string;
    error?: string;
    help: string;
    select?: HTMLSelectElement | undefined;
  } = $props();

  const id = $props.id();
  const people = createQuery(() => peopleQuery());
  const teams = createQuery(() => teamsQuery());
  const active = $derived((people.data ?? []).filter((p) => p.state === "active"));
  const failed = $derived(
    people.isError && !people.data ? people.error : teams.isError && !teams.data ? teams.error : undefined,
  );
  const loading = $derived(!failed && (people.isPending || teams.isPending));

  function retry() {
    if (people.isError) void people.refetch();
    if (teams.isError) void teams.refetch();
  }
</script>

<div class="k-field" class:k-field--error={error}>
  <label for="{id}-o">{m.ownerLabel()}</label>
  <div class="k-select-wrap">
    <select
      id="{id}-o"
      class="k-select"
      bind:this={select}
      bind:value
      aria-invalid={error ? "true" : undefined}
      aria-describedby={error ? `${id}-e ${id}-h` : `${id}-h`}
    >
      <option value="">{loading ? m.ownerLoading() : m.ownerPick()}</option>
      {#if active.length}
        <optgroup label={m.ownerPeople()}>
          {#each active as p (p.id)}<option value="person:{p.id}">{p.name}</option>{/each}
        </optgroup>
      {/if}
      {#if teams.data?.length}
        <optgroup label={m.ownerTeams()}>
          {#each teams.data as t (t.id)}<option value="team:{t.id}">{t.name}</option>{/each}
        </optgroup>
      {/if}
    </select>
    <Icon name="cd" small />
  </div>
  <p class="help" id="{id}-h">{help}</p>
  {#if error}<p class="k-field-msg" id="{id}-e">{error}</p>{/if}
  {#if failed}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <div class="stack">
        <p>{m.ownerFailed({ reason: failed instanceof ApiError ? failed.message : String(failed) })}</p>
        <div><button type="button" class="k-btn k-btn--sm" onclick={retry}>{m.retry()}</button></div>
      </div>
    </div>
  {/if}
</div>
