<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The attempts to send events to one webhook, newest first: when, which event, which try, and what the address
     answered. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { onMount } from "svelte";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/webhooks.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { accepted, type Webhook } from "./model.ts";
  import { deliveriesQuery } from "./queries.ts";

  let { ws, webhook, onclose }: { ws: string; webhook: Webhook; onclose: () => void } = $props();

  const id = $props.id();
  const list = createInfiniteQuery(() => deliveriesQuery(ws, webhook.id));
  const attempts = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "medium" }),
  );
  let heading: HTMLHeadingElement | undefined = $state();
  onMount(() => heading?.focus());
</script>

<section class="k-panel wh-deliveries" aria-labelledby="{id}-d">
  <h2 id="{id}-d" tabindex="-1" bind:this={heading}>{m.deliveriesTitle({ name: webhook.name })}</h2>
  <p>{m.deliveriesIntro()}</p>
  {#if list.isPending}
    <Loading lines={3} />
  {:else if list.isError && !list.isFetchNextPageError && attempts.length === 0}
    <ErrorState error={list.error} read onRetry={() => list.refetch()} />
  {:else if attempts.length === 0}
    <Empty title={m.deliveriesEmptyTitle()} body={m.deliveriesEmptyBody()} icon="hist" />
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.deliveriesTitle({ name: webhook.name })}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colAt()}</th>
            <th>{m.colAnswer()}</th>
            <th>{m.colAttempt()}</th>
            <th>{m.colTook()}</th>
            <th>{m.colEvent()}</th>
          </tr>
        </thead>
        <tbody>
          {#each attempts as a (`${a.event_id} ${a.attempt} ${a.at}`)}
            <tr>
              <td class="lead" data-label={m.colAt()}>{when.format(Date.parse(a.at))}</td>
              <td data-label={m.colAnswer()}>
                <span class="k-badge {accepted(a.status) ? 'k-badge--ok' : 'k-badge--err'}">
                  {a.status ?? m.noAnswer()}
                </span>
              </td>
              <td data-label={m.colAttempt()}>{a.attempt}</td>
              <td data-label={m.colTook()}>{durationText(a.duration_ms, locale())}</td>
              <td class="mono" data-label={m.colEvent()}>{a.event_id}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More {list} label={m.deliveriesMore()} />
  {/if}
  <div class="wh-acts">
    <button class="k-btn" type="button" disabled={list.isFetching} onclick={() => list.refetch()}>
      <Icon name="refresh" />{m.refresh()}
    </button>
    <button class="k-btn" type="button" onclick={onclose}>{m.close()}</button>
  </div>
</section>
