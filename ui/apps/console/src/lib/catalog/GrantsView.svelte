<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Grants tab of a catalog page: who holds which verb on this object and
     where each row comes from, the access page's GrantsTab with the object fixed. Grant and revoke show only to a
     person who holds MANAGE on it (asked once with `access:explain` about the caller); a viewer sees the rows only.
     A failed check shows the rows read-only, says so and offers to ask again.
     Its own chunk: the catalog page loads it when the tab opens. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import "#lib/access/access.css";
  import GrantsTab from "#lib/access/GrantsTab.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import * as c from "#lib/i18n/gen/catalog.ts";
  import { managesQuery } from "#lib/access/manages.ts";
  import Loading from "#lib/states/Loading.svelte";

  let { ws, object }: { ws: string; object: string } = $props();
  const manages = createQuery(() => ({ ...managesQuery(ws, object), retry: false }));
</script>

{#if manages.isPending}
  <Loading lines={3} />
{:else}
  {#if manages.isError}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />{c.grantsManageFailed()}
      <button class="k-btn k-btn--sm" type="button" onclick={() => manages.refetch()}>{c.grantsManageRetry()}</button>
    </div>
  {/if}
  <!-- A failed check, even after one that said yes, leaves the rows read-only. -->
  <GrantsTab {ws} {object} fixed manage={!manages.isError && manages.data === true} />
{/if}
