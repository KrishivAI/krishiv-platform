<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The first page of Data, `/w/{ws}/catalog`: the tables the person may read, by schema. `?open=` is the table whose
     details are shown. Everything below the head is loaded beside it. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import type { CatalogObject } from "#lib/catalog/queries.ts";
  import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
  import { dataPage } from "#lib/data/opened.svelte.ts";
  import DataHead from "#lib/frame/DataHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/data.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const small = new MediaQuery("(max-width: 767px)");
  const phone = $derived(small.current);
  const caps = createQuery(() => capabilitiesQuery(ws));
  const create = $derived(caps.data?.create ?? []);
  const mayAdd = $derived(TABLE_LOADS_SERVED && create.includes("table"));

  const open = $derived(page.url.searchParams.get("open") || undefined);
  function address(id?: string): string {
    const url = new URL(page.url.href);
    if (id) url.searchParams.set("open", id);
    else url.searchParams.delete("open");
    return `${url.pathname}${url.search}`;
  }
  let place = $state<HTMLElement>();
  /** On a phone this is a step to another page; beside the list, one more row picked is no step of its own. */
  const show = (o: CatalogObject) =>
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(address(o.id), phone ? {} : { reset: false, replace: open !== undefined });
  async function close(): Promise<void> {
    const row = place?.querySelector<HTMLElement>("button.name[aria-current]");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    await goto(address(), { reset: false, replace: true });
    row?.focus();
  }

  // The empty page has the button itself, and no tree beside it. Not on a phone's details, which are a page.
  $effect(() => () => (dataPage.empty = false));

  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  // "+ New" opens the form here. The address then loses that parameter, so a reload does not open it again.
  $effect(() => {
    if (!create.includes("catalog") || page.url.searchParams.get("new") !== "catalog") return;
    creating = asked = true;
    const to = new URL(page.url.href);
    to.searchParams.delete("new");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(to.pathname + to.search, { replace: true, reset: false });
  });

  const search = () => import("#lib/catalog/NameSearch.svelte");
  const tables = () => import("#lib/data/Tables.svelte");
  const menu = () => import("#lib/data/DataMenu.svelte");
  const details = () => import("#lib/data/TableDetails.svelte");
  const newCatalog = () => import("#lib/catalog/NewCatalog.svelte");
</script>

{#snippet actions()}
  {#if mayAdd && !dataPage.empty}
    <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__new-table" })}>
      {m.addData()}
    </a>
  {/if}
  <Lazy load={menu}>
    {#snippet children(DataMenu)}<DataMenu {ws} {create} oncatalog={() => (creating = asked = true)} />{/snippet}
  </Lazy>
{/snippet}

<svelte:head><title>{m.tables()} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>
<div class="k-page" bind:this={place}>
  {#if !(phone && open)}
    <DataHead {ws} current="catalog" {actions} bar={phone && mayAdd && !dataPage.empty} />
    {#if phone && !dataPage.empty}
      <div class="find">
        <Lazy load={search}>{#snippet children(NameSearch)}<NameSearch {ws} />{/snippet}</Lazy>
      </div>
    {/if}
    <Lazy load={tables} loading={Loading}>
      {#snippet children(Tables)}
        <Tables {ws} {phone} {mayAdd} {open} onopen={show} onempty={(e) => (dataPage.empty = e)} />
      {/snippet}
    </Lazy>
  {/if}
  {#if open}
    <Lazy load={details} loading={phone ? Loading : undefined}>
      {#snippet children(TableDetails)}
        {#key open}<TableDetails {ws} id={open} {phone} list={address()} {close} />{/key}
      {/snippet}
    </Lazy>
  {/if}
</div>

{#if asked}
  <Lazy load={newCatalog}>
    {#snippet children(NewCatalog)}<NewCatalog {ws} bind:open={creating} />{/snippet}
  </Lazy>
{/if}

<style>
  .find {
    min-height: 44px;
    margin-bottom: var(--space-4);
  }
</style>
