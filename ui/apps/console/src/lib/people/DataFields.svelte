<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The data of a window that gives access: what, what they can do with it and until when, then what they get. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { managesQuery } from "#lib/access/manages.ts";
  import { kindWord } from "#lib/catalog/namesearch.ts";
  import * as m from "#lib/i18n/gen/give.ts";
  import type { Level } from "#lib/share/levels.ts";
  import Combo from "#lib/ui/Combo.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import "./give.css";
  import Gets from "./Gets.svelte";
  import { canWord, ENDS, findData, giftLevels, type Gift, type Target } from "./give.ts";

  let {
    ws,
    gift = $bindable(),
    ready = $bindable(false),
    needed = false,
    sent = false,
    agent = false,
    grantee,
  }: {
    ws: string;
    /** What is chosen; `undefined` while nothing is. */
    gift?: Gift | undefined;
    /** It can be sent: nothing typed that is not something of the list, and the caller may give it. */
    ready?: boolean;
    /** Without data there is nothing to send. */
    needed?: boolean;
    /** The form was sent: now it says what is missing. */
    sent?: boolean;
    /** An agent is given less. */
    agent?: boolean;
    grantee?: string | undefined;
  } = $props();

  const client = useQueryClient();
  let target = $state.raw<Target>();
  let text = $state("");
  let wanted = $state<Level>("view");
  let days = $state<number>(0);

  const levels = $derived(giftLevels(target?.kind ?? "table", agent));
  const level = $derived(levels.includes(wanted) ? wanted : (levels[0] ?? "view"));
  const manages = createQuery(() => managesQuery(ws, target?.id ?? ""));
  const refused = $derived(target !== undefined && manages.data === false);
  const missing = $derived(target === undefined && (needed || text.trim() !== ""));
  const error = $derived(refused ? m.notYours() : sent && missing ? m.pickData() : undefined);

  // Another place has other data.
  let at = $state.raw<string>();
  $effect.pre(() => {
    if (at !== undefined && at !== ws) {
      target = undefined;
      text = "";
    }
    at = ws;
  });
  $effect(() => {
    gift = target && { target, level, days: level === "manage" ? 0 : days };
    ready = !missing && !refused;
  });
</script>

<div class="g-fields">
  {#key ws}
    <Combo
      label={m.data()}
      placeholder={m.dataPlaceholder()}
      bind:picked={target}
      bind:text
      {error}
      find={(q) => findData(client, ws, q)}
      word={(t) => kindWord(t.kind)}
    />
  {/key}
  <Field label={m.can()}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} value={level} onchange={(e) => (wanted = e.currentTarget.value as Level)}>
          {#each levels as l (l)}<option value={l}>{canWord(l)}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  <Field label={m.until()}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select
          class="k-select"
          {...at}
          disabled={level === "manage"}
          value={level === "manage" ? 0 : days}
          onchange={(e) => (days = Number(e.currentTarget.value))}
        >
          {#each ENDS as n (n)}<option value={n}>{n === 0 ? m.noEnd() : m.days({ count: n })}</option>{/each}
        </select><Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
</div>
{#if target && !refused}<Gets {ws} {target} {level} {grantee} days={level === "manage" ? 0 : days} />{/if}
