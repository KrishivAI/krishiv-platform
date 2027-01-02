<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Pipelines, `/w/{ws}/pipelines`: the pipelines the person may see, newest first. The search, the owner and the
     deleted ones are in the address. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import {
    createInfiniteQuery,
    createMutation,
    createQuery,
    keepPreviousData,
    useQueryClient,
  } from "@tanstack/svelte-query";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/pipelines-list.ts";
  import { link as viewsLink } from "#lib/i18n/gen/pipelines-views.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { managedBy, type Pipeline } from "#lib/pipelines/model.ts";
  import { pipelinesKey, pipelinesQuery, restorePipeline } from "#lib/pipelines/queries.ts";
  import { principalText } from "#lib/pipelines/people.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const deleted = $derived(page.url.searchParams.get("show") === "deleted");
  const q = $derived((page.url.searchParams.get("q") ?? "").slice(0, 320));

  const client = useQueryClient();
  const list = createInfiniteQuery(() => ({
    ...pipelinesQuery(ws, { mine, deleted, q }),
    placeholderData: keepPreviousData,
  }));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("pipeline") ?? false);
  const rows = $derived(list.data?.pages.flatMap((p) => p.items));
  const now = Date.now();

  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (!canCreate || page.url.searchParams.get("new") !== "pipeline") return;
    creating = asked = true;
    void goto(resolve("/(app)/w/[ws]/pipelines", { ws }), { replace: true, reset: false });
  });

  let removing = $state<Pipeline>();
  let confirming = $state(false);
  const restore = createMutation(() => ({
    mutationFn: (p: Pipeline) => restorePipeline(ws, p.id),
    onSuccess: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));

  function filter(change: Record<string, string>) {
    // Not SvelteURLSearchParams: svelte/reactivity would land in the file that every page loads.
    const url = new URL(page.url.href);
    for (const [key, value] of Object.entries(change)) {
      if (value) url.searchParams.set(key, value);
      else url.searchParams.delete(key);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(url, {
      replace: true,
      reset: false,
    });
  }

  // The field is ahead of the address by a pause in typing; a change of the address from elsewhere fills the field.
  let search = $state(page.url.searchParams.get("q") ?? "");
  let sent = page.url.searchParams.get("q") ?? "";
  $effect(() => {
    if (q === sent) return;
    sent = search = q;
  });
  $effect(() => {
    const text = search.trim();
    if (text === sent) return;
    const timer = setTimeout(() => {
      sent = text;
      filter({ q: text });
    }, 300);
    return () => clearTimeout(timer);
  });

  const columns: TableColumn<Pipeline>[] = $derived([
    {
      id: "name",
      name: m.colName(),
      kind: "lead",
      show: "always",
      text: (p) => p.name,
      cell: nameCell,
    },
    { id: "owner", name: m.colOwner(), text: (p) => principalText(p.owner, me.data?.id) },
    deleted
      ? { id: "deleted", name: m.deletedAt(), show: "always", text: (p) => time(p.deleted_at ?? p.updated_at) }
      : { id: "changed", name: m.colChanged(), show: "always", text: (p) => time(p.updated_at) },
    { id: "version", name: m.colVersion(), kind: "num", wide: true, text: (p) => String(p.current_version) },
    { id: "created", name: m.colCreated(), show: "optional", text: (p) => time(p.created_at) },
    {
      id: "managed",
      name: m.colManaged(),
      show: "optional",
      text: (p) => (managedBy(p) ? m.managedProject() : m.managedConsole()),
    },
  ]);
  const time = (at: string) => startedText(at, now, locale());
</script>

{#snippet nameCell(p: Pipeline)}
  <a class="k-row-link pl-name" href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: p.id })}>
    {p.name}
  </a>
  {#if p.description}<span class="pl-about">{p.description}</span>{/if}
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} help={m.help()}>
    {#snippet actions()}
      <a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines/views", { ws })}>{viewsLink()}</a>
      {#if canCreate}
        <button class="k-btn k-btn--primary" onclick={() => (creating = asked = true)}>
          <Icon name="plus" small />{m.newPipeline()}
        </button>
      {/if}
    {/snippet}
  </PageHead>
  {#if restore.isError}
    <p>{m.restoreFailed({ name: restore.variables?.name ?? "" })}</p>
    <ErrorState error={restore.error} />
  {/if}
  <LazyTable
    label={m.listLabel()}
    id="pipelines"
    key={(p: Pipeline) => p.id}
    {columns}
    list={{
      rows,
      complete: false,
      loading: list.isFetchingNextPage || list.isPlaceholderData,
      error: list.error ?? undefined,
      retry: () => void (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch()),
      more: list.hasNextPage ? () => void list.fetchNextPage() : undefined,
    }}
    clearFilters={mine || q ? () => filter({ owner: "", q: "" }) : undefined}
  >
    {#snippet filters()}
      <FilterRow
        label={m.filterLabel()}
        bind:search
        searchLabel={m.searchLabel()}
        set={(mine ? 1 : 0) + (deleted ? 1 : 0)}
      >
        <label class="k-filter">
          <span>{m.ownerLabel()}</span>
          <span class="k-select-wrap">
            <select
              class="k-select"
              value={mine ? "me" : ""}
              onchange={(event) => filter({ owner: event.currentTarget.value })}
            >
              <option value="">{m.ownerAny()}</option>
              <option value="me">{m.ownerMe()}</option>
            </select><Icon name="cd" small />
          </span>
        </label>
        <label class="k-filter">
          <span>{m.shownLabel()}</span>
          <span class="k-select-wrap">
            <select
              class="k-select"
              value={deleted ? "deleted" : ""}
              onchange={(event) => filter({ show: event.currentTarget.value })}
            >
              <option value="">{m.shownCurrent()}</option>
              <option value="deleted">{m.shownDeleted()}</option>
            </select><Icon name="cd" small />
          </span>
        </label>
      </FilterRow>
    {/snippet}
    {#snippet empty()}
      {#if deleted}
        <Empty title={m.emptyDeletedTitle()} body={m.emptyDeletedBody()} icon="pipe" />
      {:else}
        <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="pipe">
          {#snippet actions()}
            {#if canCreate}
              <button class="k-btn" onclick={() => (creating = asked = true)}>{m.newPipeline()}</button>
            {/if}
          {/snippet}
        </Empty>
      {/if}
    {/snippet}
    {#snippet acts(p: Pipeline)}
      <MoreMenu name={p.name}>
        {#snippet items(close: () => void)}
          {#if p.deleted_at}
            <button
              role="menuitem"
              onclick={() => {
                close();
                restore.mutate(p);
              }}
            >
              {m.restore()}
            </button>
          {:else}
            <a
              role="menuitem"
              href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: p.id })}
              onclick={close}
            >
              {m.openEditor()}
            </a>
            {#if !managedBy(p)}
              <button
                role="menuitem"
                class="danger"
                onclick={() => {
                  close();
                  removing = p;
                  confirming = true;
                }}
              >
                {m.remove()}
              </button>
            {/if}
          {/if}
        {/snippet}
      </MoreMenu>
    {/snippet}
  </LazyTable>
  {#if asked}
    {#await import("#lib/pipelines/NewPipeline.svelte") then { default: NewPipeline }}
      <NewPipeline {ws} bind:open={creating} />
    {:catch error}
      <ErrorState {error} onRetry={() => location.reload()} />
    {/await}
  {/if}
  {#if removing}
    {#await import("#lib/pipelines/DeletePipeline.svelte") then { default: DeletePipeline }}
      <DeletePipeline {ws} pipeline={removing} bind:open={confirming} />
    {:catch error}
      <ErrorState {error} onRetry={() => location.reload()} />
    {/await}
  {/if}
</div>

<style>
  .pl-name,
  .pl-about {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pl-about {
    color: var(--muted);
    font-size: 12px;
    font-weight: 400;
  }
</style>
