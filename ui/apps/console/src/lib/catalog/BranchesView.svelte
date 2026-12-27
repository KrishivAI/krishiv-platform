<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Branches: create, list and discard, for the whole workspace or, with `table`, for one table (its Branches
     tab, where a workspace branch that holds the table is listed too). A discarding row stays until the server has
     removed the branch. The server decides who may create and discard; a refusal says why. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createInfiniteQuery, useQueryClient } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as b from "#lib/i18n/gen/branches.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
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

  let {
    ws,
    table,
    creating = $bindable(false),
  }: {
    ws: string;
    table?: { id: string; name: string };
    /** Opens the create form: the workspace page has its button in the title row. */
    creating?: boolean;
  } = $props();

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

  $effect(() => {
    if (creating) untrack(clear);
  });

  async function copyWarehouse({ warehouse }: Branch) {
    clear();
    try {
      await navigator.clipboard.writeText(warehouse);
      done = b.copiedWarehouse({ warehouse });
    } catch {
      done = b.copyFailed({ warehouse });
    }
  }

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
      if (name.trim() === wanted) name = "";
      creating = false;
      done = b.created({ name: made.name });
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

{#if table}
  <div class="b-lead">
    <p>{b.introTable()}</p>
    <HelpTip topic={b.title()}>
      {#snippet help()}
        <p>{b.rules()}</p>
        <p>{b.limits()}</p>
      {/snippet}
    </HelpTip>
    <button class="k-btn k-btn--primary" type="button" onclick={() => (creating = true)}>{b.newHeading()}</button>
  </div>
{/if}

{#snippet problems()}
  {#if refused}<p role="alert">{refused}</p>{/if}
  {#if failed}<ErrorState error={failed.error} title={failed.title} />{/if}
{/snippet}

<FormDialog bind:open={creating} title={b.newHeading()} action={b.create()} {busy} onsubmit={create}>
  <Field label={b.name()} id="{id}-name" help={b.nameHelp()} error={nameError}>
    {#snippet control(at)}
      <input class="k-input mono" autocomplete="off" spellcheck="false" {...at} bind:value={name} />
    {/snippet}
  </Field>
  <Field label={b.days()} id="{id}-days" help={b.daysHelp()} error={daysError}>
    {#snippet control(at)}
      <input class="k-input" type="number" min="1" max={MAX_LIFE_DAYS} {...at} bind:value={days} />
    {/snippet}
  </Field>
  {#if creating}{@render problems()}{/if}
</FormDialog>

<p role="status">{done ?? ""}</p>
{#if !creating}{@render problems()}{/if}

{#if list.isPending}
  <Loading />
{:else if list.isError && !list.isFetchNextPageError}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{:else if items.length === 0 && !list.hasNextPage}
  <Empty title={b.none()} icon="db" heading={table ? 3 : 2} />
{:else}
  <div class="k-grid-wrap">
    <table class="k-grid k-grid--rows" aria-label={b.title()}>
      <thead>
        <tr>
          <th scope="col">{b.colName()}</th>
          <th scope="col">{b.colState()}</th>
          <th scope="col">{b.colTables()}</th>
          <th scope="col">{b.colEnds()}</th>
          <th scope="col" class="wide">{b.warehouse()}</th>
          <th scope="col" class="acts"><span class="sr-only">{b.colActions()}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each items as branch (branch.id)}
          {@const live = branch.state !== "discarding"}
          {@const over = ended(branch)}
          {@const at = when.format(new Date(branch.expires_at))}
          <tr>
            <td class="lead">{branch.name}</td>
            <td class="state">
              <span class="k-badge {live ? 'k-badge--ok' : 'k-badge--warn'}">{live ? b.live() : b.discarding()}</span>
            </td>
            <td>{branch.scope === "workspace" ? b.scopeWorkspace() : (branch.table_name ?? b.scopeTable())}</td>
            <td data-label={live && !over ? b.colEnds() : undefined}>
              {#if live}{over ? b.ended({ when: at }) : at}{/if}
            </td>
            <td class="wide">
              {#if live}<code>{branch.warehouse}</code>{/if}
            </td>
            <td class="acts">
              {#if live}
                <MoreMenu name={branch.name}>
                  {#snippet items(close)}
                    <button
                      role="menuitem"
                      onclick={() => {
                        close();
                        void copyWarehouse(branch);
                      }}
                    >
                      {b.copyWarehouse()}
                    </button>
                    <button
                      role="menuitem"
                      class="danger"
                      disabled={busy}
                      onclick={() => {
                        close();
                        discarding = branch;
                        discardOpen = true;
                      }}
                    >
                      {b.discard()}
                    </button>
                  {/snippet}
                </MoreMenu>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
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
  .b-lead {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    margin-bottom: var(--space-4);
    color: var(--muted);
  }
  .b-lead > button {
    margin-left: auto;
  }
</style>
