<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity: what happens and happened in the workspace, at five addresses, one for each tab. This file is the head and
     the tabs; the list and the details are loaded beside it. On a phone the details are a page of their own. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the menu's paths go through consolePath (nav.ts), which applies the base as resolve() does; the others are this page with its own query string */
  import { MediaQuery } from "svelte/reactivity";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { workspaceBase } from "#lib/frame/menu.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/activity.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { activityPages, activityTabs, opened, type ActivityTab, type Opened } from "./tabs.ts";

  let { ws, tab }: { ws: string; tab: ActivityTab } = $props();

  const TAB = {
    activity: m.tabAll,
    queries: m.tabQueries,
    runs: m.tabRuns,
    alerts: m.tabAlerts,
    requests: m.tabRequests,
  };
  const small = new MediaQuery("(max-width: 767px)");
  const phone = $derived(small.current);

  // Never a second try of a failed read from here: the list says that it failed, and has the button.
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const pages = $derived(caps.isPending ? [] : activityPages(isNotServed(caps.error) ? undefined : caps.data?.menu));
  const tabs = $derived(activityTabs(pages));
  const base = $derived(consolePath(workspaceBase(ws)));
  // A page opened by its address that the report does not name stands alone, under its own name.
  const alone = $derived(caps.isSuccess && (tabs.length < 2 || !tabs.some((t) => t.id === tab)));
  const title = $derived(alone ? TAB[tab]() : m.title());

  const health = $derived(pages.find((p) => p.id === "monitoring"));
  const mayMake = $derived(
    (tab === "alerts" || (tab === "activity" && !phone)) && (caps.data?.create.includes("alert") ?? false),
  );
  let making = $state(false);

  const open = $derived(opened(page.url.searchParams));
  const kinds = $derived(
    tab === "activity" ? tabs.map((t) => t.id).filter((id) => id !== "activity") : caps.isPending ? [] : [tab],
  );
  function address(o?: Opened): string {
    const url = new URL(page.url.href);
    if (o) url.searchParams.set("open", `${o.kind}:${o.id}`);
    else url.searchParams.delete("open");
    return `${url.pathname}${url.search}`;
  }

  let place = $state<HTMLElement>();
  /** On a phone this is a step to another page; beside the list, one more row picked is no step of its own. */
  const show = (o: Opened) => goto(address(o), phone ? {} : { reset: false, replace: open !== undefined });
  async function close(): Promise<void> {
    const row = place?.querySelector<HTMLElement>("button.name[aria-current]");
    await goto(address(), { reset: false, replace: true });
    row?.focus();
  }

  const list = () => import("./ActivityList.svelte");
  const details = () => import("./Opened.svelte");
  const window_ = () => import("./NewAlert.svelte");
</script>

{#snippet links()}
  {#each tabs as t (t.id)}
    <a class="k-tab" href={base + t.path} aria-current={t.id === tab ? "page" : undefined}>{TAB[t.id]()}</a>
  {/each}
{/snippet}
{#snippet actions()}
  {#if mayMake}
    <button class={["k-btn", phone && "k-btn--primary"]} type="button" onclick={() => (making = true)}>
      {m.newAlert()}
    </button>
  {/if}
  {#if health}
    <MoreMenu name={title}>
      {#snippet items(shut)}
        <a role="menuitem" href={base + health.path} onclick={shut}>{menuLabel("monitoring")}</a>
      {/snippet}
    </MoreMenu>
  {/if}
{/snippet}

<svelte:head><title>{title} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page" bind:this={place}>
  {#if !(phone && open)}
    <PageHead
      {title}
      tabs={alone ? undefined : links}
      tabsLabel={m.title()}
      actions={mayMake || health ? actions : undefined}
      bar={mayMake && phone}
    />
    <Lazy load={list} loading={Loading}>
      {#snippet children(ActivityList)}
        {#key `${ws} ${tab}`}<ActivityList {ws} {tab} {kinds} {phone} {open} onopen={show} />{/key}
      {/snippet}
    </Lazy>
  {/if}
  {#if open}
    <Lazy load={details} loading={phone ? Loading : undefined}>
      {#snippet children(Details)}
        <Details {ws} {open} {phone} list={address()} {close} />
      {/snippet}
    </Lazy>
  {/if}
  {#if making}
    <Lazy load={window_}>
      {#snippet children(NewAlert)}
        <NewAlert
          {ws}
          onclose={() => (making = false)}
          onmade={(id) => {
            making = false;
            void show({ kind: "alert", id });
          }}
        />
      {/snippet}
    </Lazy>
  {/if}
</div>
