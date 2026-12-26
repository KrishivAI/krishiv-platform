<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a change would affect. It advises and never stops the change: an answer that is late or fails says so and
     leaves the button alone. Every answer says that there may be effects the caller cannot see. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { type Change, impactQuery, pageOf } from "./lineage.ts";
  import { kindText, labelOf } from "./words.ts";

  let { ws, node, of }: { ws: string; node: string; of: Change } = $props();

  // Read each time it is asked: an answer kept from an earlier look could miss what came since.
  const impact = createQuery(() => ({ ...impactQuery(ws, node, of), staleTime: 0, gcTime: 0, retry: false }));
  const groups = $derived((impact.data?.groups ?? []).filter((g) => g.nodes.length > 0));
  const count = $derived(groups.reduce((n, g) => n + g.nodes.length, 0));
</script>

<div class="i-notice" role="status" aria-busy={impact.isPending}>
  {#if impact.isPending}
    <p>{m.affectsLoading()}</p>
  {:else if impact.isError}
    <p>{m.affectsFailed()}</p>
  {:else}
    {#if count === 0}
      <p>{impact.data.truncated ? m.affectsCut() : m.affectsNone()}</p>
    {:else}
      <p>{m.affects({ count })}</p>
      <dl>
        {#each groups as g (g.kind)}
          <dt>{kindText(g.kind)}</dt>
          <dd>
            <ul>
              {#each g.nodes as n (n.id)}
                {@const href = pageOf(ws, n)}
                <li>
                  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- pageOf resolves it -->
                  {#if href}<a {href}>{labelOf(n)}</a>{:else}{labelOf(n)}{/if}
                </li>
              {/each}
            </ul>
          </dd>
        {/each}
      </dl>
      {#if impact.data.truncated}<p>{m.affectsMore()}</p>{/if}
    {/if}
    <p>{m.affectsHidden()}</p>
  {/if}
</div>

<style>
  .i-notice {
    display: grid;
    gap: var(--space-2);
  }
  .i-notice p,
  .i-notice dl,
  .i-notice dd {
    margin: 0;
  }
  .i-notice dl {
    display: grid;
    gap: var(--space-1);
    max-height: 14rem;
    overflow: auto;
  }
  .i-notice dt {
    color: var(--muted);
  }
  .i-notice ul {
    margin: 0;
    padding-left: var(--space-4);
  }
  .i-notice li {
    overflow-wrap: anywhere;
  }
</style>
