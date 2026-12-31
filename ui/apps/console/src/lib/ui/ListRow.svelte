<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One row of a list, the same on every page: what it is, one line about it, and at the right what a person compares or
     does. It stands in `<ul class="k-list">`.

       <ListRow icon="err" tone="err" name={j.name} href={path} line={m.failedToday()} end={m.next({ at })} /> -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the caller resolves the address */
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";
  import type { IconName } from "./icons.ts";

  let {
    icon,
    tone,
    name,
    href,
    onselect,
    current = false,
    cut = false,
    line,
    end,
    children,
  }: {
    icon?: IconName;
    /** The icon says that something is wrong; the line says it in words. */
    tone?: "err" | "warn";
    name: string;
    /** Where the row leads; without it the name is text. */
    href?: string | undefined;
    /** Makes the row a button, for a row that opens something on this page. */
    onselect?: (() => void) | undefined;
    /** What this row opens is shown now. */
    current?: boolean;
    /** A name that is a long text, such as a query, takes one line and ends in "…". */
    cut?: boolean;
    line?: string | undefined;
    /** At the right: a few words, or buttons. */
    end?: string | Snippet | undefined;
    /** Between the text and the right: small bars. */
    children?: Snippet;
  } = $props();
</script>

<li class={["k-item", (href || onselect) && "k-item--link", cut && "k-item--cut"]}>
  {#if icon}<span class={["ic", tone]}><Icon name={icon} /></span>{/if}
  <div class="txt">
    {#if href}<a class="name" {href}>{name}</a>{:else if onselect}
      <button type="button" class="name" aria-current={current ? "true" : undefined} onclick={onselect}>{name}</button>
    {:else}<span class="name">{name}</span>{/if}
    {#if line}<span class="line">{line}</span>{/if}
  </div>
  {@render children?.()}
  {#if typeof end === "string"}<span class="end">{end}</span>
  {:else if end}<div class="end">{@render end()}</div>{/if}
</li>
