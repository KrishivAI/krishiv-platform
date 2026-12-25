<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog's one search field: a dotted name opens its page through the lookup (alias rules are the server's).
     One field per page: beside the tree where there is one, under the title on a phone. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { addressOf, PAGE_PREFIX } from "./address.ts";
  import { lookupQuery, nameParts } from "./objects.ts";

  let { ws }: { ws: string } = $props();

  const client = useQueryClient();
  const uid = $props.id();
  let name = $state("");
  let finding = $state(false);
  /** The name that was looked for, and why it did not open. */
  let failed = $state<{ name: string; error: unknown }>();
  const notFound = $derived(failed?.error instanceof ApiError && failed.error.status === 404);

  async function find() {
    const wanted = name.trim();
    if (finding || wanted === "" || wanted.startsWith(PAGE_PREFIX)) return;
    finding = true;
    failed = undefined;
    try {
      const hit = (await client.fetchQuery({ ...lookupQuery(ws, wanted), retry: false })).items[0];
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf builds the page's address
      if (hit) await goto(addressOf(ws, ...nameParts(hit.full_name)));
    } catch (error) {
      failed = { name: wanted, error };
    } finally {
      finding = false;
    }
  }
</script>

<form
  class="s"
  role="search"
  aria-label={m.explorerTitle()}
  onsubmit={(e) => {
    e.preventDefault();
    void find();
  }}
>
  <label class="sr-only" for="{uid}-name">{m.findLabel()}</label>
  <input
    id="{uid}-name"
    class="k-input"
    type="text"
    placeholder={m.findPlaceholder()}
    autocomplete="off"
    autocapitalize="off"
    spellcheck="false"
    enterkeyhint="go"
    oninput={() => (failed = undefined)}
    bind:value={name}
  />
  <button class="k-btn k-btn--icon" type="submit" aria-label={m.findGo()} disabled={finding || name.trim() === ""}>
    <Icon name="search" />
  </button>
</form>
{#if notFound}
  <p class="none" role="alert">{m.findNone({ name: failed?.name ?? "" })}</p>
{:else if failed}
  <ErrorState read error={failed.error} onRetry={find} />
{/if}

<style>
  .s {
    display: flex;
    gap: var(--space-2);
  }
  .s input {
    flex: 1;
    min-width: 0;
  }
  .none {
    margin: var(--space-2) 0 0;
    overflow-wrap: anywhere;
  }
</style>
