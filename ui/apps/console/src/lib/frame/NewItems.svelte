<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The entries of "+ New" in their groups. On a page of the catalog the entries that take a schema start in the open
     one, which the menu names at its top. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- `base` has the console's base applied (consolePath in nav.ts) */
  import { page } from "$app/state";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { groupLabel } from "./labels";
  import { NEW_GROUPS, newEntries, newLabel, newPath, type Origin, takenBy } from "./new";

  let { kinds, base, close }: { kinds: readonly string[]; base: string; close: () => void } = $props();

  const creatable = $derived(newEntries(kinds));
  const origin = $derived.by((): Origin => {
    const [cat, sch] = addressParts(page.url.pathname);
    const into = cat && sch ? addressName([cat, sch]) : undefined;
    return into === undefined ? {} : { into };
  });
  const startsFrom = $derived(creatable.map((e) => takenBy(e, origin)).find((name) => name !== undefined));
</script>

{#if startsFrom}<div class="lbl k-new-from">{m.startsFrom({ object: startsFrom })}</div>{/if}
{#each NEW_GROUPS as g (g)}
  {@const entries = creatable.filter((e) => e.group === g)}
  {#if entries.length}
    <div role="group" aria-label={groupLabel(g)}>
      <div class="lbl" aria-hidden="true">{groupLabel(g)}</div>
      {#each entries as e (e.create)}
        <a role="menuitem" href={base + newPath(e, origin)} onclick={close}>
          {newLabel(e.create)}{#if takenBy(e, origin)}<Icon name="table" small />{/if}
        </a>
      {/each}
    </div>
  {/if}
{/each}
