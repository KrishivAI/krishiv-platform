<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Markdown read by `markdown.ts`, rendered as elements (never as HTML): a text cell, and a Python
     cell's `text/markdown` output, whose headings stand one level lower. -->
<script lang="ts">
  import type { Block, Inline } from "#lib/notebooks/markdown.ts";

  let { blocks, under = 2 }: { blocks: Block[]; under?: number } = $props();
</script>

{#snippet inl(list: Inline[])}
  {#each list as x, i (i)}
    {#if x.t === "text"}{x.v}{:else if x.t === "code"}<code>{x.v}</code>{:else if x.t === "strong"}<strong>
        {@render inl(x.c)}
      </strong>{:else if x.t === "em"}<em>
        {@render inl(x.c)}
      </em>{:else}<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an outside http(s) or mailto address (safeHref), never a console path --><a
        href={x.href}
        target="_blank"
        rel="noopener noreferrer"
      >
        {@render inl(x.c)}
      </a>{/if}
  {/each}
{/snippet}

{#snippet blk(list: Block[])}
  {#each list as b, i (i)}
    {#if b.t === "h"}
      <svelte:element this={`h${Math.min(b.level + under, 6)}`} class="nb-md-h">{@render inl(b.c)}</svelte:element>
    {:else if b.t === "p"}
      <p>{@render inl(b.c)}</p>
    {:else if b.t === "pre"}
      <pre class="nb-text">{b.v}</pre>
    {:else if b.t === "ul"}
      <ul>
        {#each b.items as it, j (j)}<li>{@render inl(it)}</li>{/each}
      </ul>
    {:else if b.t === "ol"}
      <ol start={b.start}>
        {#each b.items as it, j (j)}<li>{@render inl(it)}</li>{/each}
      </ol>
    {:else if b.t === "quote"}
      <blockquote>{@render blk(b.c)}</blockquote>
    {:else}
      <hr />
    {/if}
  {/each}
{/snippet}

<div class="nb-md">{@render blk(blocks)}</div>
