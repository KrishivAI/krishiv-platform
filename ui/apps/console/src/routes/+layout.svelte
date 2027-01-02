<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- loginHref, enrolHref (nav.ts) resolve the page and add `next` */
  import "#lib/ui/tokens.css";
  import "#lib/ui/ui.css";
  import "../app.css";
  import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
  import { navigating, page } from "$app/state";
  import { QueryClientProvider } from "@tanstack/svelte-query";
  import { enrolHref, loginHref, setOpening } from "#lib/nav.ts";
  import { tellTabs } from "#lib/person.ts";
  import { chunkLoaded } from "#lib/prefs.ts";
  import { makeQueryClient } from "#lib/frame-query.ts";
  import SignedIn from "#lib/frame/SignedIn.svelte";

  let { children } = $props();

  // TA5.4: a `401` anywhere goes to `/login?next=`; a restricted session's `403 second_factor_required` goes to
  // `/enrol?next=`. The pages before sign-in handle their own.
  // The other tabs hear it once for each leave: one that asks then, and is refused too, leaves as well.
  let leaving = false;
  const leaveFor = (href: (here: string) => string) => () => {
    if (page.route.id?.startsWith("/(public)")) return;
    if (!leaving) tellTabs(null);
    leaving = true;
    queryClient.clear();
    void goto(href(page.url.pathname + page.url.search), { replaceState: true });
  };
  const queryClient = makeQueryClient(leaveFor(loginHref), leaveFor(enrolHref));

  beforeNavigate(({ to, willUnload, complete }) => {
    // Another site, or closing the tab: no page of this build is being opened.
    if (willUnload) return;
    setOpening(to?.url.href);
    // A navigation the page stopped (unsaved changes) never lands: what it was opening is forgotten. One replaced by
    // another leaves that other's address.
    complete.catch(() => setOpening(navigating.to?.url.href));
  });
  afterNavigate(() => {
    leaving = false;
    setOpening(undefined);
    // An error page is not a load that worked: the one reload stays used, so a chunk still missing does not loop.
    if (!page.error) chunkLoaded(location.href);
  });
</script>

<QueryClientProvider client={queryClient}>
  {#if page.route.id?.startsWith("/(app)")}
    <SignedIn>{@render children()}</SignedIn>
  {:else}
    {@render children()}
  {/if}
</QueryClientProvider>
