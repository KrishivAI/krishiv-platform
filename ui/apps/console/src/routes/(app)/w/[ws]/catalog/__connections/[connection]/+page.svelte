<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's page, `/w/{ws}/catalog/__connections/{connection}` (U1.5; external databases): where it signs in,
     what its last test found, its read limits, and who holds sessions on the database (people who manage it only). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import ConnectionCheck from "#lib/catalog/ConnectionCheck.svelte";
  import { connectionQuery, connectionSessionsQuery } from "#lib/catalog/external.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.connection ?? "");
  const registerHref = $derived(
    `${resolve("/(app)/w/[ws]/catalog/__connect", { ws })}?connection=${encodeURIComponent(id)}`,
  );
  const connection = createQuery(() => ({ ...connectionQuery(ws, id), retry: false }));
  const sessions = createInfiniteQuery(() => connectionSessionsQuery(ws, id));
  const held = $derived(sessions.data?.pages.flatMap((p) => p.items) ?? []);
  const hidden = $derived(sessions.error instanceof ApiError && sessions.error.status === 403);
  const number = $derived(new Intl.NumberFormat(locale()));
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  // Only what the connection says: a limit it leaves out is the server's to choose.
  const limits = $derived.by(() => {
    const o = connection.data?.options;
    if (!o) return [];
    const sessionsMax = o["read.max_sessions"];
    const seconds = o["read.statement_timeout_seconds"];
    const rows = o["read.max_estimated_rows"];
    const replica = o["read.replica_host"];
    return [
      ...(sessionsMax === undefined ? [] : [{ label: m.limitSessions(), value: number.format(sessionsMax) }]),
      ...(seconds === undefined
        ? []
        : [{ label: m.limitTimeout(), value: m.limitSeconds({ seconds: number.format(seconds) }) }]),
      ...(rows === undefined ? [] : [{ label: m.limitRows(), value: number.format(rows) }]),
      ...(replica ? [{ label: m.limitReplica(), value: replica }] : []),
    ];
  });
</script>

<svelte:head><title>{connection.data?.name ?? m.connections()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  {#if connection.isPending}
    <Loading lines={5} />
  {:else if connection.isError}
    <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
  {:else}
    {@const o = connection.data.options}
    <div class="k-page-head">
      <div>
        <h1>{connection.data.name}</h1>
        <p class="sub">{m.connectionMeta({ user: o.user, host: o.host, database: o.database })}</p>
      </div>
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, plus its query string -->
      <a class="k-btn" href={registerHref}>{m.connectionRegister()}</a>
    </div>
    <div class="stack">
      {#key id}<ConnectionCheck {ws} {id} />{/key}
      {#if limits.length > 0}
        <section>
          <h2>{m.limits()}</h2>
          <dl class="c-limits">
            {#each limits as l (l.label)}<dt>{l.label}</dt>
              <dd>{l.value}</dd>{/each}
          </dl>
        </section>
      {/if}
      <section>
        <h2>{m.sessions()}</h2>
        {#if sessions.isPending}
          <Loading lines={2} />
        {:else if hidden}
          <p class="muted">{m.sessionsHidden()}</p>
        {:else if sessions.isError}
          <ErrorState error={sessions.error} onRetry={() => sessions.refetch()} />
        {:else if held.length === 0}
          <p class="muted">{m.sessionsNone()}</p>
        {:else}
          <table class="k-grid k-grid--cards" aria-label={m.sessions()}>
            <thead>
              <tr><th>{m.sessionsCompute()}</th><th>{m.sessionsCount()}</th><th>{m.sessionsSince()}</th></tr>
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
          {#if sessions.hasNextPage}
            <button class="k-btn k-btn--ghost" type="button" onclick={() => sessions.fetchNextPage()}>
              {m.dbMore()}
            </button>
          {/if}
        {/if}
      </section>
    </div>
  {/if}
</div>

<style>
  .c-limits {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: var(--space-2) var(--space-4);
    margin: 0;
  }
  .c-limits dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
