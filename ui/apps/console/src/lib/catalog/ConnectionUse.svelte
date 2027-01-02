<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The rest of a connection's "Overview" tab: its read limits, and who holds sessions on the database (people who
     manage it only). Loaded with that tab, so the page stays within its size. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import { connectionSessionsQuery, type Connection } from "./external.ts";
  import { CONNECTION_SESSIONS_SERVED } from "./served.ts";

  let { ws, connection }: { ws: string; connection: Connection } = $props();

  const sessions = createInfiniteQuery(() => ({
    ...connectionSessionsQuery(ws, connection.id),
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
    const o = connection.options;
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
          {#each held as s (s.id)}
            <tr>
              <td class="lead" data-label={m.sessionsCompute()}>
                {s.compute ?? m.sessionsOwn()}
                {#if s.kind === "check" || s.kind === "listing"}
                  <span class="k-badge">{s.kind === "check" ? m.sessionsCheck() : m.sessionsListing()}</span>
                {/if}
              </td>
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
