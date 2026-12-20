<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Branches: create, list and discard, for the whole workspace or, with `table`, for one table (its Branches
     tab, where a workspace branch that holds the table is listed too). A discarding row stays until the server has
     removed the branch. The server decides who may create and discard; a refusal says why. -->
<script lang="ts">
  import { createInfiniteQuery, useQueryClient } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as b from "#lib/i18n/gen/branches.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import {
    branchesQuery,
    branchRefusal,
    createBody,
    createBranch,
    DEFAULT_LIFE_DAYS,
    discardBranch,
    ended,
    lifeOk,
    MAX_LIFE_DAYS,
    nameProblem,
    type Branch,
  } from "./branches.ts";

  let { ws, table }: { ws: string; table?: { id: string; name: string } } = $props();

  const client = useQueryClient();
  const list = createInfiniteQuery(() => branchesQuery(ws, table?.id));
  const items = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const reread = () => client.invalidateQueries({ queryKey: keys.branchAll(ws) });
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const id = $props.id();

  let name = $state("");
  let days = $state<number | null>(DEFAULT_LIFE_DAYS);
  let nameError = $state<string | undefined>();
  let daysError = $state<string | undefined>();
  let failed = $state<{ error: unknown; title: string } | undefined>();
  /** A refusal with its own words, and the last thing done. */
  let refused = $state<string | undefined>();
  let done = $state<string | undefined>();
  let busy = $state(false);
  let discarding = $state<Branch | undefined>();
  let discardOpen = $state(false);

  function clear() {
    nameError = daysError = refused = done = undefined;
    failed = undefined;
  }

  async function create() {
    if (busy) return;
    clear();
    const wanted = name.trim();
    const problem = nameProblem(wanted);
    const life = days ?? 0;
    if (problem) nameError = problem === "reserved" ? b.nameReserved() : b.nameInvalid();
    if (!lifeOk(life)) daysError = b.daysInvalid();
    if (nameError || daysError) {
      document.getElementById(nameError ? `${id}-name` : `${id}-days`)?.focus();
      return;
    }
    busy = true;
    try {
      const made = await createBranch(ws, createBody(wanted, life, table?.id));
      done = b.created({ name: made.name });
      if (name.trim() === wanted) name = "";
      await reread();
    } catch (error) {
      const why = branchRefusal(error);
      // A refusal of a name marks the field only while it still holds that name; one typed since is not judged.
      const same = name.trim() === wanted;
      if (why === "exists" && same) nameError = b.exists();
      else if (why === "exists") refused = b.existsNamed({ name: wanted });
      else if (why === "reserved" && same) nameError = b.nameReserved();
      else if (why === "reserved") refused = b.reservedNamed({ name: wanted });
      else if (why === "too_many") refused = b.tooMany();
      else if (why === "forbidden") refused = table ? b.createForbiddenTable() : b.createForbidden();
      else failed = { error, title: b.createFailed() };
      if (nameError) document.getElementById(`${id}-name`)?.focus();
    } finally {
      busy = false;
    }
  }

  async function discard(branch: Branch) {
    clear();
    busy = true;
    try {
      await discardBranch(ws, branch.id);
      done = b.discarded({ name: branch.name });
      await reread();
    } catch (error) {
      const why = branchRefusal(error);
      if (why === "forbidden") refused = b.discardForbidden({ name: branch.name });
      else if (why === "gone") {
        done = b.discardGone({ name: branch.name });
        await reread();
      } else failed = { error, title: b.discardFailed() };
    } finally {
      busy = false;
      discardOpen = false;
    }
  }
</script>

<p>{table ? b.introTable() : b.intro()}</p>
<p>{b.limits()}</p>

<h2 id="{id}-new">{b.newHeading()}</h2>
<form
  class="b-new"
  novalidate
  aria-labelledby="{id}-new"
  onsubmit={(e) => {
    e.preventDefault();
    void create();
  }}
>
  <div class="k-field" class:k-field--error={nameError}>
    <label for="{id}-name">{b.name()}</label>
    <input
      id="{id}-name"
      class="k-input mono"
      autocomplete="off"
      spellcheck="false"
      aria-invalid={nameError ? "true" : undefined}
      aria-describedby={nameError ? `${id}-name-h ${id}-name-e` : `${id}-name-h`}
      bind:value={name}
    />
    <p class="help" id="{id}-name-h">{b.nameHelp()}</p>
    {#if nameError}<p class="k-field-msg" id="{id}-name-e">{nameError}</p>{/if}
  </div>
  <div class="k-field" class:k-field--error={daysError}>
    <label for="{id}-days">{b.days()}</label>
    <input
      id="{id}-days"
      class="k-input"
      type="number"
      min="1"
      max={MAX_LIFE_DAYS}
      aria-invalid={daysError ? "true" : undefined}
      aria-describedby={daysError ? `${id}-days-h ${id}-days-e` : `${id}-days-h`}
      bind:value={days}
    />
    <p class="help" id="{id}-days-h">{b.daysHelp()}</p>
    {#if daysError}<p class="k-field-msg" id="{id}-days-e">{daysError}</p>{/if}
  </div>
  <button class="k-btn k-btn--primary" type="submit" disabled={busy}>{b.create()}</button>
</form>

<p role="status">{done ?? ""}</p>
{#if refused}<p role="alert">{refused}</p>{/if}
{#if failed}<ErrorState error={failed.error} title={failed.title} />{/if}

{#if list.isPending}
  <Loading />
{:else if list.isError && !list.isFetchNextPageError}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{:else if items.length === 0 && !list.hasNextPage}
  <Empty title={b.none()} body="" icon="db" />
{:else}
  <ul class="b-list" aria-label={b.title()}>
    {#each items as branch (branch.id)}
      <li>
        <strong>{branch.name}</strong>
        <span>{branch.scope === "workspace" ? b.scopeWorkspace() : (branch.table_name ?? b.scopeTable())}</span>
        {#if branch.state === "discarding"}
          <span class="k-badge k-badge--warn">{b.discarding()}</span>
        {:else}
          <span>{(ended(branch) ? b.ended : b.ends)({ when: when.format(new Date(branch.expires_at)) })}</span>
          <span>{b.warehouse()} <code>{branch.warehouse}</code></span>
          <button
            class="k-btn k-btn--sm"
            type="button"
            aria-label={b.discardNamed({ name: branch.name })}
            disabled={busy}
            onclick={() => {
              discarding = branch;
              discardOpen = true;
            }}
          >
            {b.discard()}
          </button>
        {/if}
      </li>
    {/each}
  </ul>
  <More {list} label={b.more()} />
{/if}

{#if discarding}
  {@const branch = discarding}
  <Confirm
    bind:open={discardOpen}
    danger
    title={b.discardTitle({ name: branch.name })}
    action={b.discardAction()}
    {busy}
    onconfirm={() => discard(branch)}
  >
    {#if branch.scope === "workspace"}<p>{b.discardWorkspace()}</p>{/if}
    <p>{b.discardBody()}</p>
  </Confirm>
{/if}

<style>
  p + h2 {
    margin-top: var(--space-6);
  }
  .b-new {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-4);
    align-items: start;
    margin-block: var(--space-4);
  }
  .b-new .k-btn {
    /* Level with the inputs, under their labels. */
    margin-top: calc(var(--space-6) + var(--space-1));
  }
  @media (max-width: 767px) {
    .b-new .k-btn {
      margin-top: 0;
    }
  }
  .b-list {
    display: grid;
    gap: var(--space-3);
    padding: 0;
    list-style: none;
  }
  .b-list li {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    align-items: center;
  }
  .b-list code {
    overflow-wrap: anywhere;
  }
</style>
