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
  import { initialsOf } from "./initials.ts";

  let {
    icon,
    person = false,
    tone,
    name,
    href,
    line,
    end,
    children,
  }: {
    icon?: IconName;
    /** The row is a person: their initials stand in place of an icon. */
    person?: boolean;
    /** The icon says that something is wrong; the line says it in words. */
    tone?: "err" | "warn";
    name: string;
    /** Where the row leads; without it the name is text. */
    href?: string | undefined;
    line?: string | Snippet | undefined;
    /** At the right: a few words, or buttons. */
    end?: string | Snippet | undefined;
    /** Between the text and the right: small bars. */
    children?: Snippet;
  } = $props();
</script>

<li class={["k-item", href && "k-item--link"]}>
  {#if person}<span class="k-avatar" aria-hidden="true" data-initials={initialsOf(name)}></span>
  {:else if icon}<span class={["ic", tone]}><Icon name={icon} /></span>{/if}
  <div class="txt">
    {#if href}<a class="name" {href}>{name}</a>{:else}<span class="name">{name}</span>{/if}
    {#if typeof line === "string"}{#if line}<span class="line">{line}</span>{/if}
    {:else if line}<span class="line">{@render line()}</span>{/if}
  </div>
  {@render children?.()}
  {#if typeof end === "string"}<span class="end">{end}</span>
  {:else if end}<div class="end">{@render end()}</div>{/if}
</li>
