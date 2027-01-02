<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A dashboard, `/w/{ws}/dashboards/{dashboard}`: its panels one after another, read with the viewer's rights on
     their compute, for the period and the variables in the address. `?change=1` arranges them; filters, SQL panels and
     the compute are changed on a page of their own. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { choiceSearch, readChoices, runBody, type Choices } from "#lib/dashboards/choices.ts";
  import { hasRows, readDashboard } from "#lib/dashboards/document.ts";
  import { fixedPanels } from "#lib/dashboards/fixed.ts";
  import { fills, flows, linesOf, WIDE_COLUMNS } from "#lib/dashboards/flow.ts";
  import Filters from "#lib/dashboards/Filters.svelte";
  import PageMenu from "#lib/dashboards/PageMenu.svelte";
  import Period from "#lib/dashboards/Period.svelte";
  import { dashboardQuery, dashboardsKey, runQuery, savedSince } from "#lib/dashboards/queries.ts";
  import { savedTextsQuery } from "#lib/dashboards/saved.ts";
  import { clockText, isMe, noCompute, refreshText } from "#lib/dashboards/text.ts";
  import Tile from "#lib/dashboards/Tile.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as panelText from "#lib/i18n/gen/dashboards-panel.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.dashboard ?? "");
  const object = createQuery(() => dashboardQuery(ws, id));
  const me = createQuery(() => meQuery());
  const d = $derived(object.data ? readDashboard(object.data.document) : undefined);
  const choices = $derived<Choices>(d ? readChoices(page.url.searchParams, d) : { range: null, variables: {} });
  const version = $derived(object.data?.version);
  const run = createQuery(() => ({
    ...runQuery(ws, id, {
      version,
      refresh: d?.refresh ?? "off",
      enabled: d !== undefined && d.panels.some(hasRows),
      // A newer version may have other queries and another compute: its run is refused, not taken for this one's.
      request: { ...runBody(choices), ...(version === undefined ? {} : { version }) },
    }),
    // The panels keep their last rows while the next choice is read; another dashboard starts empty.
    placeholderData: (before, query) => (query?.queryKey[3] === id ? before : undefined),
  }));
  /** Somebody saved between the read and the run: nothing ran, and the version that is stored now is read. */
  const newer = $derived(savedSince(run.error));
  // Once for each refusal: a later one tries again, when that read failed.
  let readAfter = "";
  let looked = $state("");
  const refusal = $derived(`${id} ${run.errorUpdatedAt}`);
  $effect(() => {
    const answer = refusal;
    if (!newer || answer === readAfter) return;
    readAfter = answer;
    untrack(() => void object.refetch().then(() => (looked = answer)));
  });
  /** That refusal is no failure while its cause is looked for, nor once the new version runs. */
  const runError = $derived(newer && (object.isError || looked !== refusal) ? null : run.error);
  /** Its panels run by themselves once it is there. */
  const unread = $derived(newer && object.isError);
  const refresh = () => void (newer ? object.refetch() : run.refetch());
  const parts = $derived(new Map(run.data?.panels.map((p) => [p.panel, p])));
  const phone = new MediaQuery("(max-width: 767px)");
  const panels = $derived(d?.panels ?? []);
  const lines = $derived(linesOf(panels));
  /** Panels that only follow each other may be more in a row of a very wide window; others stay where they were put. */
  const widens = $derived(
    flows(panels) &&
      fills(
        panels.map((p) => p.grid.w),
        WIDE_COLUMNS,
      ),
  );
  const title = $derived(d?.title || object.data?.name || panelText.untitled());
  const refused = $derived(noCompute(run.error));
  const offer = $derived(object.data ? undefined : offerOf(object.error));
  const missing = $derived(object.error instanceof ApiError && object.error.status === 404);
  const every = $derived(d ? refreshText(d.refresh) : null);
  let now = $state(Date.now());

  const client = useQueryClient();
  const texts = createQuery(() =>
    savedTextsQuery(
      ws,
      d && d.time_range !== null ? d.panels : [],
      client,
      Math.max(run.dataUpdatedAt, run.errorUpdatedAt),
    ),
  );
  /** The charts that stay as they are when another period is chosen: each says so. */
  const fixed = $derived(d && d.time_range !== null ? fixedPanels(d, texts.data ?? new Map()) : new Set<string>());
  const history = $derived(page.url.searchParams.has("history"));
  /** The version whose row is open in the panel. */
  const opened = $derived(Number(page.url.searchParams.get("version")) || undefined);
  let menu = $state<PageMenu>();
  const historyPanel = () => import("#lib/dashboards/History.svelte");
  /** The dashboard was restored, or somebody else saved it: the panels run again when its version is another. */
  async function saved() {
    await object.refetch();
    for (const list of ["list", "home"]) void client.invalidateQueries({ queryKey: [...dashboardsKey(ws), list] });
  }
  function closeHistory() {
    open(choices, false);
    menu?.focus();
  }
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  /** The address holds what the page shows: the choices, whether the History panel is open, and at which version. */
  function open(c: Choices, withHistory: boolean, number?: number) {
    if (!d) return;
    let search = choiceSearch(c, d);
    if (withHistory) search += `${search ? "&" : "?"}history=1${number ? `&version=${number}` : ""}`;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(home + search, {
      replace: true,
      reset: false,
    });
  }

  /** The address the browser would not copy. */
  let uncopied = $state("");
  const uid = $props.id();

  const mayChange = $derived(object.data !== undefined && may(object.data, "WRITE"));
  const asksChange = $derived(page.url.searchParams.has("change"));
  /** The dashboard being changed. It stays open when a later read refuses or fails: what was changed is not saved. */
  let begun = $state<string | null>(null);
  $effect(() => {
    if (!asksChange) begun = null;
    else if (mayChange) begun = id;
  });
  const changing = $derived(asksChange && (mayChange || begun === id));
  const changePart = () => import("#lib/dashboards/Change.svelte");
  const home = $derived(resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: id }));
  const range = $derived(choices.range ?? d?.time_range ?? null);
  /** What the address says besides `change`, so that Done comes back to the same period. */
  const search = $derived(d ? choiceSearch(choices, d) : "");
  const changeAt = $derived(`${home}${search}${search ? "&" : "?"}change=1`);

  /** On a phone the filters are behind one button, which says how many of them are set. */
  const folded = $derived(phone.current && d !== undefined && d.variables.length > 0);
  let filtersOpen = $state(false);
  const set = $derived([...new URLSearchParams(search).keys()].filter((key) => key !== "range").length);
</script>

{#snippet toList()}<a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards", { ws })}>{m.backToList()}</a>{/snippet}

<svelte:head><title>{d ? title : m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page db-page">
  {#if changing && object.data}
    <Lazy load={changePart} loading={Loading}>
      {#snippet children(Change)}
        {#key id}
          {#if object.data}
            <Change
              {ws}
              object={object.data}
              {choices}
              run={run.data}
              error={unread ? object.error : runError}
              {now}
              retry={refresh}
              back={home + search}
              onSaved={saved}
            />
          {/if}
        {/key}
      {/snippet}
    </Lazy>
  {:else if object.isPending}
    <Loading lines={5} />
  {:else if offer}
    <Refused {ws} {offer} />
  {:else if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="dash" heading={1} actions={toList} />
  {:else if !object.data || !d}
    <h1 class="sr-only">{m.title()}</h1>
    <ErrorState error={object.error} onRetry={() => object.refetch()} />
  {:else}
    <PageHead {title} back={{ href: resolve("/(app)/w/[ws]/dashboards", { ws }), label: m.title() }}>
      {#snippet actions()}
        {#if d.time_range !== null && range !== null}
          <Period own={d.time_range} {range} choose={(r) => open({ ...choices, range: r }, history, opened)} />
        {/if}
        {#if folded}
          <button
            class="k-btn"
            type="button"
            aria-expanded={filtersOpen}
            aria-controls="{uid}-filters"
            onclick={() => (filtersOpen = !filtersOpen)}
          >
            {set > 0 ? frame.filtersSet({ n: set }) : frame.filters()}
            <Icon name="cd" small />
          </button>
        {/if}
        {#if mayChange && !folded}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string -->
          <a class="k-btn" href={changeAt}>{m.change()}</a>
        {/if}
        <PageMenu
          bind:this={menu}
          {title}
          change={mayChange && folded ? changeAt : undefined}
          refresh={d.panels.some(hasRows)
            ? run.isFetching || (newer && object.isFetching)
              ? null
              : refresh
            : undefined}
          history={() => open(choices, !history)}
          uncopied={(address) => (uncopied = address)}
        />
      {/snippet}
    </PageHead>
    {#if uncopied}
      <div class="k-field" role="alert">
        <label for="{uid}-link">{m.copyFailed()}</label>
        <input id="{uid}-link" class="k-input" readonly value={uncopied} onfocus={(e) => e.currentTarget.select()} />
      </div>
    {/if}
    {#if history}
      {#key id}
        <Lazy load={historyPanel}>
          {#snippet children(History)}
            <History
              id="db-history"
              {ws}
              dashboard={id}
              version={object.data?.version ?? 0}
              {opened}
              mayRestore={mayChange}
              {d}
              onOpen={(number) => open(choices, true, number)}
              onSaved={saved}
              onClose={closeHistory}
            />
          {/snippet}
        </Lazy>
      {/key}
    {/if}
    <Filters
      {d}
      {choices}
      choose={(c) => open(c, history, opened)}
      id="{uid}-filters"
      hidden={folded && !filtersOpen}
    />
    {#if d.panels.length === 0}
      <Empty title={m.noPanelsTitle()} body={m.noPanelsBody()} icon="dash" />
    {:else if refused}
      <Empty title={m.noComputeTitle()} body={m.noComputeBody()} icon="lock" actions={toList} />
    {:else}
      {#if runError}<ErrorState error={runError} onRetry={() => run.refetch()} />{/if}
      {#if unread}<ErrorState error={object.error} onRetry={refresh} />{/if}
      {#if (!runError || run.data) && !unread}
        <div class="db-wide">
          <div class={["db-flow", widens ? "db-flow--18" : "db-flow--placed"]}>
            {#each panels as p (`${id}/${p.id}`)}
              <Tile
                {ws}
                panel={p}
                run={parts.get(p.id)}
                renewing={run.isFetching && run.data !== undefined}
                {now}
                retry={refresh}
                fixed={fixed.has(p.id)}
                flow
                lines={lines.get(p.id)}
              />
            {/each}
          </div>
        </div>
      {/if}
    {/if}
    <p class="db-about">
      {d.compute ? m.runsOn({ compute: d.compute }) : m.runsOnDefault()}
      {isMe(object.data.created_by, me.data?.id) ? m.ownedByYou() : m.ownedBy({ owner: object.data.created_by.name })}
      {#if run.data && !run.isPlaceholderData}
        {m.updatedAt({ time: clockText(run.dataUpdatedAt, now, locale()) })}
      {/if}
      {#if every}{every}.{/if}
    </p>
  {/if}
</div>
