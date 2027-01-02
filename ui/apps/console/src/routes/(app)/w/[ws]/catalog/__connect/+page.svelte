<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Register a database, `/w/{ws}/catalog/__connect`. Step 1 picks a connection or makes one: the kind first, from the
     connectors this server has (`?kind=`), then the form its manifest describes. The connection is then kept in the
     address (`?connection=`), so a reload loses nothing. Step 2 tests it and gives the database its catalog name; the
     server decides what is allowed, so a test that says no does not block the button. It ends on the database's own
     page. While the server takes no catalog over a connection (`FOREIGN_CATALOGS_SERVED`), step 1 stands alone and
     ends on the connection's page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { connectorsQuery, kindName, modeName } from "#lib/catalog/connectors.ts";
  import { connectionsQuery } from "#lib/catalog/connections.ts";
  import { CONNECTION_TEST_SERVED, FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as t from "#lib/i18n/gen/states.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const making = () => import("#lib/catalog/NewConnection.svelte");
  const registering = () => import("#lib/catalog/RegisterDatabase.svelte");

  const ws = $derived(page.params.ws ?? "");
  const uid = $props.id();
  const chosen = $derived(page.url.searchParams.get("connection") ?? "");
  const kind = $derived(chosen === "" ? (page.url.searchParams.get("kind") ?? "") : "");
  const here = $derived(resolve("/(app)/w/[ws]/catalog/__connect", { ws }));
  // Only a database becomes a catalog. Every other kind ends on its connection's page.
  const registers = (of: string) => FOREIGN_CATALOGS_SERVED && of === "postgres";
  const choose = (id: string, of: string) =>
    registers(of)
      ? // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page resolved, plus its query string
        goto(`${here}?connection=${encodeURIComponent(id)}`)
      : goto(resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: id }));
  const alone = $derived(!FOREIGN_CATALOGS_SERVED && chosen === "");
  const title = $derived.by(() => {
    if (kind !== "") return n.newKind({ kind: kindName(kind) });
    return alone ? m.connectNew() : m.connectTitle();
  });
  const intro = $derived.by(() => {
    if (alone) return m.connectIntroAlone();
    if (chosen === "") return m.connectIntro1();
    return CONNECTION_TEST_SERVED ? m.connectIntro2() : m.connectIntro2NoTest();
  });

  // Step 1.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("connection") ?? false);
  // One who may make connections picks a kind; an existing one is offered when it leads to a catalog, or to one who
  // can only use what is there.
  const offerExisting = $derived(FOREIGN_CATALOGS_SERVED || (caps.data !== undefined && !canCreate));
  const picking = $derived(chosen === "" && kind === "");
  const list = createInfiniteQuery(() => ({ ...connectionsQuery(ws), enabled: picking && offerExisting }));
  const existing = $derived(
    (list.data?.pages.flatMap((p) => p.items) ?? []).filter((k) => !FOREIGN_CATALOGS_SERVED || registers(k.kind)),
  );
  const kinds = createQuery(() => ({ ...connectorsQuery(ws), enabled: picking && canCreate }));
  let picked = $state("");
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>

{#snippet field(
  id: string,
  label: string,
  help: string,
  value: string,
  set: (v: string) => void,
  problem: string | undefined,
  short = false,
)}
  <Field id="{uid}-{id}" {label} {help} error={problem} {short}>
    {#snippet control(at)}
      <input
        class="k-input"
        type="text"
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        {...at}
        {value}
        oninput={(e) => set(e.currentTarget.value)}
      />
    {/snippet}
  </Field>
{/snippet}

<div class="k-page">
  <PageHead {title} lead={intro} back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.title() }} />

  {#if chosen !== ""}
    <Lazy load={registering} loading={Loading}>
      {#snippet children(RegisterDatabase)}<RegisterDatabase {ws} {chosen} {field} />{/snippet}
    </Lazy>
  {:else if caps.isPending}
    <Loading lines={5} />
  {:else if caps.isError && !caps.data}
    <!-- Without the answer, "no connection to use" would be a guess: say the check failed. -->
    <ErrorState read error={caps.error} onRetry={() => caps.refetch()} />
  {:else if kind !== "" && canCreate}
    {#key `${ws} ${kind}`}
      <Lazy load={making} loading={Loading}>
        {#snippet children(NewConnection)}
          <NewConnection {ws} {kind} onmade={(id) => choose(id, kind)}>
            {#snippet cancel()}
              <a class="k-btn" href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>{t.cancel()}</a>
            {/snippet}
          </NewConnection>
        {/snippet}
      </Lazy>
    {/key}
  {:else if offerExisting && list.isPending}
    <Loading lines={5} />
  {:else if offerExisting && list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if !canCreate && existing.length === 0 && !list.hasNextPage}
    <Empty title={m.connectNone()} body={m.connectNoneBody()} icon="lock" />
  {:else}
    <div class="stack">
      {#if canCreate}
        <section aria-labelledby="{uid}-kinds">
          <h2 id="{uid}-kinds">{n.pickTitle()}</h2>
          {#if kinds.isPending}
            <Loading lines={2} />
          {:else if kinds.isError}
            <ErrorState read error={kinds.error} onRetry={() => kinds.refetch()} />
          {:else if kinds.data.length === 0}
            <Empty title={n.pickNone()} body={n.pickNoneBody()} icon="db" />
          {:else}
            <ul class="x-kinds">
              {#each kinds.data as connector (connector.kind)}
                <li>
                  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page resolved, plus its query string -->
                  <a href="{here}?kind={encodeURIComponent(connector.kind)}">
                    <Icon name="db" />
                    <span class="x-kind">{kindName(connector.kind)}</span>
                    <span class="muted">{connector.modes.map(modeName).join(" · ")}</span>
                  </a>
                </li>
              {/each}
            </ul>
          {/if}
        </section>
      {/if}
      {#if offerExisting && (existing.length > 0 || list.hasNextPage)}
        <form
          class="stack"
          aria-label={n.useExisting()}
          onsubmit={(e) => {
            e.preventDefault();
            const known = existing.find((k) => k.id === picked);
            if (known) void choose(known.id, known.kind);
          }}
        >
          {#if canCreate}<h2>{n.useExisting()}</h2>{/if}
          <div class="k-form-row">
            <Field id="{uid}-pick" label={m.connectPick()}>
              {#snippet control(at)}
                <select class="k-input" {...at} bind:value={picked}>
                  <option value="" disabled>{m.connectChoose()}</option>
                  {#each existing as known (known.id)}<option value={known.id}>{known.name}</option>{/each}
                </select>
              {/snippet}
            </Field>
          </div>
          <More {list} label={m.dbMore()} />
          <div class="row">
            <button class="k-btn k-btn--primary" disabled={picked === ""}>{m.connectContinue()}</button>
          </div>
        </form>
      {/if}
    </div>
  {/if}
</div>

<style>
  .x-kinds {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 15rem), 1fr));
    gap: var(--space-3);
    margin: var(--space-3) 0 0;
    padding: 0;
    list-style: none;
  }
  .x-kinds a {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: var(--space-1) var(--space-2);
    align-items: center;
    height: 100%;
    padding: var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    color: inherit;
    text-decoration: none;
  }
  .x-kinds a:hover {
    border-color: var(--border-strong);
  }
  .x-kinds .muted {
    grid-column: 2;
  }
  .x-kind {
    font-weight: 600;
  }
</style>
