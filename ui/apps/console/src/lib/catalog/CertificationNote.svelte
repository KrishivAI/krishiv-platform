<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Who certified or deprecated the object, why, whether it changed since, and what to use in place of a deprecated
     one. The server leaves the replacement out when the person may not see it. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/certification.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { addressOf } from "./address.ts";
  import { certificationsQuery, idIn, markOf } from "./certification.ts";
  import { nameParts } from "./objects.ts";
  import { objectQuery } from "./queries.ts";

  let { ws, object, dateText }: { ws: string; object: string; dateText: (iso: string) => string } = $props();

  const all = createQuery(() => certificationsQuery(ws));
  const c = $derived(all.data?.find((c) => c.object === object));
  const mark = $derived(markOf(c));
  const instead = createQuery(() => ({
    ...objectQuery(ws, c?.replacement ? idIn(c.replacement) : ""),
    enabled: c?.replacement !== undefined,
    retry: false,
  }));
</script>

{#if c && mark}
  {@const by = { name: c.certified_by.name ?? c.certified_by.id, date: dateText(c.certified_at) }}
  <div class="k-callout" class:k-callout--ok={mark === "certified"} class:k-callout--warn={mark !== "certified"}>
    <Icon name={mark === "certified" ? "check" : "warn"} />
    <div class="note">
      <strong>{mark === "deprecated" ? m.deprecatedBy(by) : m.certifiedBy(by)}</strong>
      {#if c.note}<p>{c.note}</p>{/if}
      {#if mark === "changed" && c.changed_since}<p>{m.changedSince({ date: dateText(c.changed_since) })}</p>{/if}
      {#if instead.data}
        <p>
          {m.useInstead()}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an object's page, from its name -->
          <a href={addressOf(ws, ...nameParts(instead.data.full_name))}>{instead.data.full_name}</a>
        </p>
      {/if}
    </div>
  </div>
{/if}

<style>
  .note {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
  }
</style>
