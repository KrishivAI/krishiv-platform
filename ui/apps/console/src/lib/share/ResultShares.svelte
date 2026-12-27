<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The result shares of Shared with me and Shared by me. They are a table of their own: a share of rows has an end and a
     state, and gives no access level. A person ends their own here. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { endText } from "#lib/access/ends.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { api, ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/resultshare.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { shareKeys } from "./keys.ts";
  import { isLive, reasonText, stateWord, type ResultShare } from "./results.ts";

  let { ws, mine, rows }: { ws: string; mine: boolean; rows: ResultShare[] } = $props();
  const id = $props.id();
  const client = useQueryClient();

  let asked = $state.raw<ResultShare>();
  let asking = $state(false);
  let heading: HTMLHeadingElement | undefined = $state();

  const end = createMutation(() => ({
    mutationFn: async (share: string) => {
      try {
        await api.DELETE("/api/v1/w/{ws}/result-shares/{share}", { params: { path: { ws, share } } });
      } catch (e) {
        // 410: it ended before this did, which is what was asked for.
        if (!(e instanceof ApiError && e.status === 410)) throw e;
      }
    },
    onSuccess: () => {
      asking = false;
      heading?.focus();
    },
    onError: () => (asking = false),
    onSettled: () => client.invalidateQueries({ queryKey: shareKeys.results(ws) }),
  }));
  const problem = $derived(
    end.error ? m.endFailed({ reason: end.error instanceof ApiError ? end.error.message : String(end.error) }) : "",
  );
</script>

<section aria-labelledby="{id}-h">
  <h2 id="{id}-h" tabindex="-1" bind:this={heading}>{m.listTitle()}</h2>
  {#if problem}
    <div class="k-callout k-callout--err" role="alert">
      <Icon name="warn" />
      <p>{problem}</p>
    </div>
  {/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listTitle()}>
    <table class="k-grid k-grid--rows">
      <thead>
        <tr>
          <th scope="col">{m.listName()}</th>
          <th scope="col">{m.listState()}</th>
          <th scope="col">{mine ? m.listTo() : m.listFrom()}</th>
          <th scope="col">{m.listEnd()}</th>
          {#if mine}<th scope="col"><span class="sr-only">{m.endNow()}</span></th>{/if}
        </tr>
      </thead>
      <tbody>
        {#each rows as s (s.id)}
          <tr>
            <td class="lead">
              <a href={resolve("/(app)/w/[ws]/files/results/[share]", { ws, share: s.id })}>{s.title}</a>
            </td>
            <td class="state wraps">
              <span>
                {stateWord(s.state)}
                {#if !isLive(s)}<span class="why muted">{reasonText(s)}</span>{/if}
              </span>
            </td>
            <td class="wraps" data-label={mine ? m.listTo() : m.listFrom()}>
              <span>{mine ? (s.people ?? []).map(nameOf).join(", ") : nameOf(s.shared_by)}</span>
            </td>
            <td data-label={m.listEnd()}>
              <time datetime={s.ended_at ?? s.ends_at}>{endText(s.ended_at ?? s.ends_at)}</time>
            </td>
            {#if mine}
              <td>
                {#if isLive(s)}
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-label={m.endNowOf({ title: s.title })}
                    onclick={() => {
                      end.reset();
                      asked = s;
                      asking = true;
                    }}
                  >
                    {m.endNow()}
                  </button>
                {/if}
              </td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>
<Confirm
  bind:open={asking}
  title={m.endTitle()}
  action={m.endNow()}
  danger
  busy={end.isPending}
  onconfirm={() => asked && end.mutate(asked.id)}
>
  <p>{m.endBody({ title: asked?.title ?? "" })}</p>
</Confirm>

<style>
  section {
    margin-block-start: var(--space-6);
  }
  h2 {
    margin-block-end: var(--space-3);
  }
  .why {
    display: block;
  }
  .wraps {
    white-space: normal;
    overflow-wrap: anywhere;
  }
</style>
