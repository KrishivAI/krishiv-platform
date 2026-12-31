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
  import { chunkLoaded } from "#lib/prefs.ts";
  import { frameKeys, makeQueryClient } from "#lib/frame-query.ts";
  import { readAgain } from "#lib/read-again.ts";

  let { children } = $props();

  // TA5.4: a `401` anywhere goes to `/login?next=`; a restricted session's `403 second_factor_required` goes to
  // `/enrol?next=`. The pages before sign-in handle their own.
  // Whether the person was signed in on the page they leave; kept until the next page is open, since a second `401`
  // finds the answers gone.
  let wasIn = false;
  const leaveFor = (href: (here: string, wasIn: boolean) => string) => () => {
    if (page.route.id?.startsWith("/(public)")) return;
    wasIn ||= queryClient.getQueryData(frameKeys.me()) !== undefined;
    queryClient.clear();
    void goto(href(page.url.pathname + page.url.search, wasIn), { replaceState: true });
  };
  const queryClient = makeQueryClient(leaveFor(loginHref), leaveFor(enrolHref));
  $effect(() => readAgain(queryClient));

  beforeNavigate(({ to, willUnload, complete }) => {
    // Another site, or closing the tab: no page of this build is being opened.
    if (willUnload) return;
    setOpening(to?.url.href);
    // A navigation the page stopped (unsaved changes) never lands: what it was opening is forgotten. One replaced by
    // another leaves that other's address.
    complete.catch(() => setOpening(navigating.to?.url.href));
  });
  afterNavigate(() => {
    wasIn = false;
    setOpening(undefined);
    // An error page is not a load that worked: the one reload stays used, so a chunk still missing does not loop.
    if (!page.error) chunkLoaded(location.href);
  });
</script>

<QueryClientProvider client={queryClient}>
  {@render children()}
</QueryClientProvider>
