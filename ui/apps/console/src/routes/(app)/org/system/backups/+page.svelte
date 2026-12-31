<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The backups made, `/org/system/backups`, and how to restore one. The schedule and "Back up now" are on the System
     page. A restore is a command to run on the host, never a button here: it replaces the database this page is served
     from. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as own from "#lib/i18n/gen/backupspage.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import BackupList from "#lib/org/BackupList.svelte";
  import { backupsQuery } from "#lib/org/backups.ts";
  import BackupSetUp from "#lib/org/BackupSetUp.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const list = createInfiniteQuery(() => backupsQuery());
  $effect(() => getLive()?.watch(["backup.create", "backup.finish", "backup.expire"]));

  const backups = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const tab = $derived(page.url.searchParams.get("tab") === "restore" ? "restore" : "backups");
  const restore = () => import("#lib/org/BackupRestore.svelte");
</script>

<svelte:head>
  <title>{own.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

{#snippet tabs()}
  {@const here = resolve("/(app)/org/system/backups")}
  <a class="k-tab" href={here} aria-current={tab === "backups" ? "page" : undefined}>{own.title()}</a>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
  <a class="k-tab" href="{here}?tab=restore" aria-current={tab === "restore" ? "page" : undefined}>
    {own.restoreTab()}
  </a>
{/snippet}

<div class="k-page">
  <PageHead
    title={own.title()}
    back={{ href: resolve("/(app)/org/system"), label: own.systemHealth() }}
    help={own.help()}
    {tabs}
    tabsLabel={own.views()}
  />
  {#if list.isPending}
    <Loading lines={4} />
  {:else if !list.data}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if tab === "restore"}
    <Lazy load={restore} loading={Loading}>
      {#snippet children(Restore)}<Restore {backups} more={list.hasNextPage} />{/snippet}
    </Lazy>
  {:else if backups.length === 0}
    <BackupSetUp />
  {:else}
    <BackupList {backups} />
    <More {list} label={own.more()} />
  {/if}
</div>
