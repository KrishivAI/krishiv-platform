<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's page, `/w/{ws}/catalog/__connections/{connection}` (external databases): where it signs in,
     what its last test found, its read limits, its live changes (PostgreSQL), and who holds sessions on the database (people who manage it only). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { canManage, choiceLabel, fieldLabel, kindName, optionsOf } from "#lib/catalog/connectors.ts";
  import { connectionQuery, connectionSessionsQuery } from "#lib/catalog/external.ts";
  import {
    CONNECTION_SESSIONS_SERVED,
    CONNECTION_TEST_SERVED,
    FOREIGN_CATALOGS_SERVED,
    LIVE_CHANGES_SERVED,
  } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as live from "#lib/i18n/gen/livechanges.ts";
  import * as wizard from "#lib/i18n/gen/livewizard.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const check = () => import("#lib/catalog/ConnectionCheck.svelte");
  const secrets = () => import("#lib/catalog/ConnectionSecrets.svelte");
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
  const sessions = createInfiniteQuery(() => ({
    ...connectionSessionsQuery(ws, id),
    enabled: CONNECTION_SESSIONS_SERVED,
  }));
  const held = $derived(sessions.data?.pages.flatMap((p) => p.items) ?? []);
  const hidden = $derived(sessions.error instanceof ApiError && sessions.error.status === 403);
  const number = $derived(new Intl.NumberFormat(locale()));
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
  // Only what the connection says: a limit it leaves out is the server's to choose, or not for the caller to see (the
  // user and the limits are for people who manage the connection).
  const limits = $derived.by(() => {
    const o = connection.data?.options;
    if (!o) return [];
    const sessionsMax = o["read.max_sessions"];
    const seconds = o["read.statement_timeout_seconds"];
    const rows = o["read.max_estimated_rows"];
    const replica = o["read.replica_host"];
    return [
      ...(sessionsMax == null ? [] : [{ label: m.limitSessions(), value: number.format(sessionsMax) }]),
      ...(seconds == null
        ? []
        : [{ label: m.limitTimeout(), value: m.limitSeconds({ seconds: number.format(seconds) }) }]),
      ...(rows == null ? [] : [{ label: m.limitRows(), value: number.format(rows) }]),
      ...(replica ? [{ label: m.limitReplica(), value: replica }] : []),
    ];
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
    <Empty title={n.missing()} body={n.missingBody()} icon="db" />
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
        <a class="k-btn k-btn--primary" href={copyHref}>{wizard.startTopic()}</a>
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
        ...(hasChanges ? [{ id: "changes", label: live.tab() }] : []),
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
        {#if limits.length > 0}
          <section>
            <h2>{m.limits()}</h2>
            <Facts items={limits} />
          </section>
        {/if}
        {#if CONNECTION_SESSIONS_SERVED}
          <section>
            <h2>{m.sessions()}</h2>
            {#if sessions.isPending}
              <Loading lines={2} />
            {:else if hidden}
              <p class="muted">{m.sessionsHidden()}</p>
            {:else if sessions.isError && !sessions.isFetchNextPageError}
              <ErrorState error={sessions.error} onRetry={() => sessions.refetch()} />
            {:else if held.length === 0 && !sessions.hasNextPage}
              <p class="muted">{m.sessionsNone()}</p>
            {:else}
              <table class="k-grid k-grid--rows" aria-label={m.sessions()}>
                <thead>
                  <tr>
                    <th scope="col">{m.sessionsCompute()}</th>
                    <th scope="col">{m.sessionsCount()}</th>
                    <th scope="col">{m.sessionsSince()}</th>
                  </tr>
                </thead>
                <tbody>
                  {#each held as s, i (i)}
                    <tr>
                      <td class="lead" data-label={m.sessionsCompute()}>{s.compute}</td>
                      <td data-label={m.sessionsCount()}>{number.format(s.slots)}</td>
                      <td data-label={m.sessionsSince()}>{when.format(Date.parse(s.granted_at))}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
              <More list={sessions} label={m.dbMore()} />
            {/if}
          </section>
        {/if}
      </div>
    {/if}
    {#if manages && dropAsked}
      <Lazy load={drop}>
        {#snippet children(DropConnection)}<DropConnection {ws} connection={of} bind:open={dropping} />{/snippet}
      </Lazy>{/if}
  {/if}
</div>
