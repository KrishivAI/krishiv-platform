<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's test: what the last one found, each answer with the server's reason and fix, and the
     button that runs it again. The test runs on a compute, so it takes a moment; leaving the page stops only the
     waiting. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as check from "#lib/i18n/gen/connectioncheck.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { capabilitiesQuery, testConnection, type Operation } from "./external.ts";

  let { ws, id }: { ws: string; id: string } = $props();

  const client = useQueryClient();
  const uid = $props.id();
  const found = createQuery(() => capabilitiesQuery(ws, id));
  const leaving = new AbortController();
  $effect(() => () => leaving.abort());

  const test = createMutation(() => ({
    mutationFn: () => testConnection(ws, id, leaving.signal),
    onSettled: () => client.invalidateQueries({ queryKey: keys.connectionCapabilities(ws, id) }),
  }));
  const unfinished = $derived(test.isSuccess && (test.data as Operation | undefined)?.state !== "succeeded");
  const answers = $derived(
    found.data
      ? [
          { label: check.canQuery(), is: found.data.can_query },
          { label: check.canReplicate(), is: found.data.can_replicate },
          { label: check.canFreshRead(), is: found.data.can_fresh_read },
          { label: check.canSync(), is: found.data.can_sync },
        ]
      : [],
  );
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
</script>

<section class="k-panel" aria-labelledby="{uid}-t">
  <div class="k-panel-head">
    <h2 id="{uid}-t">{check.checkTitle()}</h2>
    <span class="spacer"></span>
    <button class="k-btn k-btn--sm" type="button" disabled={test.isPending} onclick={() => test.mutate()}>
      {check.checkRun()}
    </button>
  </div>
  <div class="k-panel-body stack">
    <p role="status" class="muted" class:sr-only={!test.isPending}>{test.isPending ? check.checkRunning() : ""}</p>
    {#if test.isError}
      <ErrorState error={test.error} title={check.checkFailed()} />
    {:else if unfinished}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <p>{check.checkFailed()}</p>
          <p>{test.data?.error?.message ?? check.checkFailedBody()}</p>
        </div>
      </div>
    {/if}
    {#if found.isPending}
      <Loading lines={4} />
    {:else if found.isError}
      <ErrorState error={found.error} onRetry={() => found.refetch()} />
    {:else if !found.data}
      <p>{check.checkNever()}</p>
    {:else}
      <p class="muted">
        {check.checkWhen({ when: when.format(Date.parse(found.data.checked_at)) })}
        {#if found.data.server_version}· {check.checkVersion({ version: found.data.server_version })}{/if}
      </p>
      <ul class="cc-list" aria-label={check.checkTitle()}>
        {#each answers as a (a.label)}
          <li>
            <span class="k-badge" class:k-badge--ok={a.is.ok}>{a.is.ok ? m.checkYes() : m.checkNo()}</span>
            <div>
              <span>{a.label}</span>
              {#if !a.is.ok && a.is.reason}<p class="muted">{a.is.reason}</p>{/if}
              {#if !a.is.ok && a.is.fix}<p>{a.is.fix}</p>{/if}
            </div>
          </li>
        {/each}
      </ul>
      {#each found.data.warnings as w, i (i)}
        <div class="k-callout k-callout--warn"><Icon name="warn" />{w}</div>
      {/each}
      {#if found.data.identity_by_address}<p class="muted">{check.checkByAddress()}</p>{/if}
    {/if}
  </div>
</section>

<style>
  .cc-list {
    display: grid;
    gap: var(--space-3);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .cc-list li {
    display: flex;
    gap: var(--space-3);
    align-items: baseline;
  }
  .cc-list p {
    margin: 0;
  }
</style>
