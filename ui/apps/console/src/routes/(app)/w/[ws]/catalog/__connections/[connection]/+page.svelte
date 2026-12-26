<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's page, `/w/{ws}/catalog/__connections/{connection}` (external databases): where it signs in,
     what its last test found, its read limits, and who holds sessions on the database (people who manage it only). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { connectionQuery, connectionSessionsQuery } from "#lib/catalog/external.ts";
  import { CONNECTION_SESSIONS_SERVED, CONNECTION_TEST_SERVED, FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const check = () => import("#lib/catalog/ConnectionCheck.svelte");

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
  {:else if connection.isError}
    <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
  {:else}
    {@const o = connection.data.options}
    {#snippet kind()}<span class="k-badge">{m.connectPick()}</span>{/snippet}
    {#snippet register()}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
      <a class="k-btn k-btn--primary" href={registerHref}>{m.connectionRegister()}</a>
    {/snippet}
    <PageHead
      title={connection.data.name}
      back={{ href: resolve("/(app)/w/[ws]/catalog", { ws }), label: c.title() }}
      badge={kind}
      actions={FOREIGN_CATALOGS_SERVED ? register : undefined}
    />
    <Facts
      items={[
        { label: m.fieldHost(), value: o.host },
        ...(o.port == null ? [] : [{ label: m.fieldPort(), value: String(o.port) }]),
        { label: m.fieldDatabase(), value: o.database },
        ...(o.user ? [{ label: m.fieldUser(), value: o.user }] : []),
        ...(connection.data.secret_refs?.password
          ? [{ label: m.connectionSecret(), value: connection.data.secret_refs.password }]
          : []),
        { label: c.factCreated(), value: when.format(Date.parse(connection.data.created_at)) },
      ]}
    />
    <div class="stack">
      {#if CONNECTION_TEST_SERVED}{#key id}<Lazy load={check}>
            {#snippet children(ConnectionCheck)}<ConnectionCheck {ws} {id} />{/snippet}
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
</div>
