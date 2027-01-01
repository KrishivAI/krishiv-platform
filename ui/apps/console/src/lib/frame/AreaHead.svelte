<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of a page that shares its menu entry with others (Activity, and the two kinds of requests under it), or
     that has views (Access): the entry's name, then the pages as tabs. A person who may open only one of them sees that page under its own
     name, without tabs. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the menu's paths go through consolePath (nav.ts), which applies the base as resolve() does */
  import type { Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { ACCESS_TABS, type AccessTab } from "#lib/access/tabs.ts";
  import { waitingQuery } from "./waits.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { isRequests, shownMenu, workspaceBase } from "#lib/frame/menu.ts";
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
    entry: "activity" | "access" | "requests";
    /** The open tab: a page's id, or a view of the access page. */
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
  const shown = $derived(
    shownMenu(isNotServed(caps.error) ? undefined : (caps.data?.menu ?? [])).find(
      (e) => e.id === (entry === "access" ? "admin" : "activity"),
    )?.pages ?? [],
  );
  const pages = $derived(
    shown.filter((p) => (entry === "access" ? p.id === "access" : isRequests(p.id) === (entry === "requests"))),
  );
  // Activity has the requests as one tab, which leads to the first of the pair.
  const inbox = $derived(entry === "activity" ? shown.find((p) => isRequests(p.id)) : undefined);
  const above = $derived(entry === "requests" ? shown.find((p) => !isRequests(p.id)) : undefined);
  const waiting = createQuery(() => ({
    ...waitingQuery(ws),
    enabled: entry === "requests" && pages.some((p) => p.id === "approvals"),
  }));
  const VIEW = { people: f.viewPeople, groups: f.viewGroups, requests: f.viewRequests, reach: f.viewReach };
  type Tab = { id: string; href: string; label: string; count: number | string };
  const tabs = $derived([
    ...pages.flatMap((p): Tab[] => {
      const href = consolePath(workspaceBase(ws)) + p.path;
      if (p.id === "requests") return [{ id: p.id, href, label: VIEW.requests(), count: counts.requests ?? 0 }];
      if (p.id !== "access")
        return [{ id: p.id, href, label: menuLabel(p.id), count: p.id === "approvals" ? (waiting.data ?? 0) : 0 }];
      // The requests have an entry of their own, for people who do not administer the workspace.
      return ACCESS_TABS.filter((t) => t !== "requests").map((t, i) => ({
        id: t,
        href: i ? `${href}?tab=${t}` : href,
        label: VIEW[t](),
        count: counts[t] ?? 0,
      }));
    }),
    ...(inbox
      ? [{ id: "inbox", href: consolePath(workspaceBase(ws)) + inbox.path, label: menuLabel("requests"), count: 0 }]
      : []),
  ]);
  // Until the report is read the entry's name stands: most people see more than one page. A page opened by its
  // address that the report does not name stands alone too.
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
  back={above && { href: consolePath(workspaceBase(ws)) + above.path, label: menuLabel("activity") }}
  {lead}
  {help}
  {actions}
  tabs={tabs.length > 1 && !alone ? links : undefined}
  tabsLabel={menuLabel(entry)}
/>
