<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of the Access page: its name, then its views as tabs. Who may not open them sees the one view under its own
     name, without tabs. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the menu's paths go through consolePath (nav.ts), which applies the base as resolve() does */
  import type { Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { ACCESS_TABS, type AccessTab } from "#lib/access/tabs.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { shownMenu, workspaceBase } from "#lib/frame/menu.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  let {
    ws,
    entry,
    current,
    title,
    lead,
    help,
    counts = {},
    actions,
  }: {
    ws: string;
    entry: "access";
    /** The open view. */
    current: string;
    /** The page's own name, for a person who sees no tabs. */
    title: string;
    lead?: string;
    help?: string;
    /** How many each view of the access page lists, where that is known; "12+" where there may be more. */
    counts?: Partial<Record<AccessTab, number | string | undefined>>;
    actions?: Snippet;
  } = $props();

  // Never a second try of a failed read from here: a page that waits for the same report would take this head away
  // while it is asked again, bring it back when it fails, and so ask without end.
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const page = $derived(
    shownMenu(isNotServed(caps.error) ? undefined : (caps.data?.menu ?? []))
      .find((e) => e.id === "admin")
      ?.pages?.find((p) => p.id === "access"),
  );
  const VIEW = { people: f.viewPeople, groups: f.viewGroups, requests: f.viewRequests, reach: f.viewReach };
  // The requests are a tab of Activity, for people who do not administer the workspace.
  const tabs = $derived.by(() => {
    if (!page) return [];
    const href = consolePath(workspaceBase(ws)) + page.path;
    return ACCESS_TABS.filter((t) => t !== "requests").map((t, i) => ({
      id: t,
      href: i ? `${href}?tab=${t}` : href,
      label: VIEW[t](),
      count: counts[t] ?? 0,
    }));
  });
  // Until the report is read the entry's name stands.
  const alone = $derived(!caps.isPending && (tabs.length < 2 || !tabs.some((t) => t.id === current)));
</script>

{#snippet links()}
  {#each tabs as t (t.id)}
    <a class="k-tab" href={t.href} aria-current={t.id === current ? "page" : undefined}>
      {t.label}{#if t.count}<span class="count">{t.count}</span>{/if}
    </a>
  {/each}
{/snippet}

<PageHead
  title={alone ? title : menuLabel(entry)}
  {lead}
  {help}
  {actions}
  tabs={tabs.length > 1 && !alone ? links : undefined}
  tabsLabel={menuLabel(entry)}
/>
