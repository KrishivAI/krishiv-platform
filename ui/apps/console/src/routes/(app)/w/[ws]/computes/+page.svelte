<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Computes: those the person may use (hidden means absent), a row each. The details of one stand beside the list, at
     `?open=<name>`; on a phone they are a page of their own. `?new=1` opens the window for a new one. The computes
     that the server made for one run come last. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- this page with its own query string */
  import { MediaQuery } from "svelte/reactivity";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import type { Compute } from "#lib/computes/model.ts";
  import { onlyCompute, toChoose } from "#lib/computes/only.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { computeLine, tone } from "#lib/computes/rows.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { ofRuns } from "#lib/i18n/gen/computes-list.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const small = new MediaQuery("(max-width: 767px)");
  const phone = $derived(small.current);
  const caps = createQuery(() => capabilitiesQuery(ws));
  const list = createQuery(() => computesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("compute") ?? false);

  $effect(() => getLive()?.watch(["compute.state"]));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(timer);
  });

  const items = $derived(list.data?.items ?? []);
  const own = $derived(items.filter(toChoose));
  const ofRun = $derived(items.filter((c) => !toChoose(c)));

  const open = $derived(page.url.searchParams.get("open") || undefined);
  const making = $derived(canCreate && page.url.searchParams.has("new"));
  function address(of: { open?: string | undefined; new?: string }): string {
    const url = new URL(page.url.href);
    url.searchParams.delete("open");
    url.searchParams.delete("new");
    for (const [key, value] of Object.entries(of)) if (value) url.searchParams.set(key, value);
    return `${url.pathname}${url.search}`;
  }

  let place = $state<HTMLElement>();
  /** On a phone this is a step to another page; beside the list, one more row picked is no step of its own. */
  const show = (name: string) =>
    goto(address({ open: name }), phone ? {} : { reset: false, replace: open !== undefined });
  async function close(): Promise<void> {
    const row = place?.querySelector<HTMLElement>("button.name[aria-current]");
    await goto(address({}), { reset: false, replace: true });
    row?.focus();
  }
  const make = () => goto(address({ open, new: "1" }), { reset: false });

  const details = () => import("#lib/computes/ComputeDetails.svelte");
  const window_ = () => import("#lib/computes/NewCompute.svelte");
</script>

{#snippet rows(of: Compute[])}
  <ul class="k-list">
    {#each of as c (c.id)}
      {@const bad = tone(c.state)}
      <ListRow
        icon={bad ?? "cpu"}
        {...bad ? { tone: bad } : {}}
        name={c.name}
        onselect={() => void show(c.name)}
        current={c.name === open}
        line={computeLine(c, now, locale())}
        end={c.size}
      />
    {/each}
  </ul>
{/snippet}
{#snippet create()}
  <button class="k-btn k-btn--primary" type="button" onclick={make}>{m.newCompute()}</button>
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page" bind:this={place}>
  {#if !(phone && open)}
    <PageHead
      title={m.title()}
      {...canCreate && onlyCompute(items) ? { lead: m.secondCompute() } : {}}
      help={m.listHelp()}
      actions={canCreate && items.length > 0 ? create : undefined}
      bar={canCreate && phone && items.length > 0}
    />
    {#if list.isPending}
      <Loading lines={4} />
    {:else if list.isError && !list.data}
      <ErrorState read error={list.error} onRetry={() => void list.refetch()} />
    {:else if items.length === 0}
      <Empty
        title={m.emptyTitle()}
        body={canCreate ? m.emptyBody() : m.emptyNoAccessBody()}
        {...canCreate ? { actions: create } : {}}
      />
    {:else}
      {#if own.length > 0}{@render rows(own)}{/if}
      {#if ofRun.length > 0}
        <section class="k-part" aria-labelledby="cl-runs">
          <h2 id="cl-runs">{ofRuns()}</h2>
          {@render rows(ofRun)}
        </section>
      {/if}
    {/if}
  {/if}
  {#if open && list.data}
    <Lazy load={details} loading={phone ? Loading : undefined}>
      {#snippet children(ComputeDetails)}
        {#key open}
          <ComputeDetails
            {ws}
            name={open}
            compute={items.find((c) => c.name === open)}
            {phone}
            list={address({})}
            {close}
          />
        {/key}
      {/snippet}
    </Lazy>
  {:else if open && phone}
    {#if list.isError}<ErrorState read error={list.error} onRetry={() => void list.refetch()} />{:else}<Loading
        lines={4}
      />{/if}
  {/if}
  {#if making}
    <Lazy load={window_}>
      {#snippet children(NewCompute)}
        <NewCompute
          {ws}
          onclose={() => void goto(address({ open }), { reset: false, replace: true })}
          onmade={(name) => void goto(address({ open: name }), { reset: false, replace: true })}
        />
      {/snippet}
    </Lazy>
  {/if}
</div>
