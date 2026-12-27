<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A line on the Usage page while a budget stops queries, with a link to the budgets. It shows nothing when no
     budget does, and nothing to a person who may not read the budgets. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQueries, createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { budgetsQuery, budgetStatusQuery } from "./budgets.ts";

  let { ws }: { ws: string } = $props();

  const budgets = createQuery(() => budgetsQuery(ws));
  const asked = $derived((budgets.data ?? []).filter((b) => b.on_exceeded === "cancel_queries"));
  const statuses = createQueries(() => ({ queries: asked.map((b) => budgetStatusQuery(ws, b.id)) }));
  const names = $derived(asked.filter((_, i) => statuses[i]?.data?.stopping_since).map((b) => b.name));
  const list = $derived(new Intl.ListFormat(locale()));
</script>

{#if names.length > 0}
  <div class="k-callout k-callout--warn stops">
    <Icon name="warn" />
    <div>
      <p>{m.stopsHere({ names: list.format(names) })}</p>
      <p><a href={resolve("/(app)/w/[ws]/usage/budgets", { ws })}>{m.seeBudgets()}</a></p>
    </div>
  </div>
{/if}

<style>
  .stops {
    margin-bottom: 12px;
  }
</style>
