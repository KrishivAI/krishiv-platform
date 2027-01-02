<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's page, `/w/{ws}/catalog/__connections/{connection}` (external databases): where it signs in,
     what its last test found, its read limits, its live changes (PostgreSQL), and who holds sessions on the database (people who manage it only). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { canManage, choiceLabel, fieldLabel, kindName, optionsOf } from "#lib/catalog/connectors.ts";
  import { connectionQuery } from "#lib/catalog/external.ts";
  import { CONNECTION_TEST_SERVED, FOREIGN_CATALOGS_SERVED, LIVE_CHANGES_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const empty = () => import("#lib/states/Empty.svelte");
  const check = () => import("#lib/catalog/ConnectionCheck.svelte");
  const secrets = () => import("#lib/catalog/ConnectionSecrets.svelte");
  const use = () => import("#lib/catalog/ConnectionUse.svelte");
  const drop = () => import("#lib/catalog/DropConnection.svelte");
  const changesTab = () => import("#lib/catalog/LiveChanges.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const tab = $derived(openTab(page.url, ["overview", "changes", "access"]));

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.connection ?? "");
  const registerHref = $derived(
    `${resolve("/(app)/w/[ws]/catalog/__connect", { ws })}?connection=${encodeURIComponent(id)}`,
  );
  const connection = createQuery(() => ({ ...connectionQuery(ws, id), retry: false }));
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const missing = $derived(connection.error instanceof ApiError && connection.error.status === 404);
  const manages = $derived(connection.data !== undefined && canManage(connection.data));
  /** Only PostgreSQL has replication slots. */
  const hasChanges = $derived(connection.data?.kind === "postgres");
  /** A topic is copied by a pipeline; tables of PostgreSQL start from their tab. */
  const hasTopics = $derived(LIVE_CHANGES_SERVED && connection.data?.kind === "kafka");
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), enabled: hasTopics }));
  const copies = $derived(hasTopics && (caps.data?.create.includes("pipeline") ?? false));
  const copyHref = $derived(
    `${resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__live" })}?connection=${encodeURIComponent(id)}`,
  );
  let dropping = $state(false);
  /** Drop was pressed once: its dialog is loaded then, and stays for its closing. */
  let dropAsked = $state(false);

  // Where it points and how it signs in: the options outside a group, as far as the caller may see them.
  const WHERE = ["host", "port", "database", "bootstrap_servers", "sasl_mechanism", "user", "tls"];
  const where = $derived.by(() => {
    const of = connection.data;
    if (!of) return [];
    const options = optionsOf(of);
    return WHERE.flatMap((name) => {
      const value = options[name];
      if (value === undefined || value === null || value === "") return [];
      return [{ label: fieldLabel(of.kind, name), value: choiceLabel(name, String(value)) }];
    });
  });
</script>

<svelte:head>
  <title>{connection.data?.name ?? m.connections()} · {inWorkspace(ws)}{f.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if connection.isPending}
    <Loading lines={5} />
  {:else if missing}
    <PageHead title={n.missing()} back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.title() }} />
    <Lazy load={empty} loading={Loading}>
      {#snippet children(Empty)}<Empty title={n.missing()} body={n.missingBody()} icon="db" />{/snippet}
    </Lazy>
  {:else if connection.isError}
    <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
  {:else}
    {@const of = connection.data}
    {#snippet kind()}<span class="k-badge">{kindName(of.kind)}</span>{/snippet}
    {#snippet actions()}
      {#if manages}
        <a
          class="k-btn"
          href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]/edit", { ws, connection: id })}
        >
          {n.edit()}
        </a>
      {/if}
      {#if FOREIGN_CATALOGS_SERVED && of.kind === "postgres"}
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
        <a class="k-btn k-btn--primary" href={registerHref}>{m.connectionRegister()}</a>
      {/if}
      {#if copies}
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
        <a class="k-btn k-btn--primary" href={copyHref}>{m.connectionTopic()}</a>
      {/if}
      {#if manages}
        <MoreMenu name={of.name}>
          {#snippet items(close)}
            <button
              role="menuitem"
              class="danger"
              onclick={() => {
                close();
                dropAsked = true;
                dropping = true;
              }}
            >
              {n.drop()}
            </button>
          {/snippet}
        </MoreMenu>
      {/if}
    {/snippet}
    <PageHead
      title={of.name}
      back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.title() }}
      badge={kind}
      actions={manages || copies || FOREIGN_CATALOGS_SERVED ? actions : undefined}
    />
    <Facts items={[...where, { label: c.factCreated(), value: when.format(Date.parse(of.created_at)) }]} />
    <Tabs
      tabs={[
        { id: "overview", label: share.overview() },
        ...(hasChanges ? [{ id: "changes", label: share.liveChanges() }] : []),
        { id: "access", label: share.access() },
      ]}
      current={tab === "changes" && !hasChanges ? "overview" : tab}
      label={share.tabsLabel()}
    />
    {#if tab === "access"}
      <Lazy load={accessTab} loading={Loading}>
        {#snippet children(AccessTab)}
          <AccessTab {ws} object="connection/{id}" name={of.name} />
        {/snippet}
      </Lazy>
    {:else if tab === "changes" && hasChanges}
      {#key id}<Lazy load={changesTab} loading={Loading}>
          {#snippet children(LiveChanges)}<LiveChanges {ws} connection={of} {manages} />{/snippet}
        </Lazy>{/key}
    {:else}
      <div class="stack">
        {#if CONNECTION_TEST_SERVED}{#key id}<Lazy load={check}>
              {#snippet children(ConnectionCheck)}<ConnectionCheck {ws} {id} />{/snippet}
            </Lazy>{/key}{/if}
        {#if manages}{#key id}<Lazy load={secrets} loading={Loading}>
              {#snippet children(ConnectionSecrets)}<ConnectionSecrets {ws} connection={of} />{/snippet}
            </Lazy>{/key}{/if}
        {#key id}<Lazy load={use} loading={Loading}>
            {#snippet children(ConnectionUse)}<ConnectionUse {ws} connection={of} />{/snippet}
          </Lazy>{/key}
      </div>
    {/if}
    {#if manages && dropAsked}
      <Lazy load={drop}>
        {#snippet children(DropConnection)}<DropConnection {ws} connection={of} bind:open={dropping} />{/snippet}
      </Lazy>{/if}
  {/if}
</div>
