<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- loginHref, enrolHref (nav.ts) resolve the page and add `next` */
  import "#lib/ui/tokens.css";
  import "#lib/ui/ui.css";
  import "../app.css";
  import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
  import { page } from "$app/state";
  import { QueryClientProvider } from "@tanstack/svelte-query";
  import { enrolHref, loginHref, setOpening } from "#lib/nav.ts";
  import { chunkLoaded, forgetSetupRedirects } from "#lib/prefs.ts";
  import { makeQueryClient } from "#lib/frame-query.ts";

  let { children } = $props();

  // TA5.4: a `401` anywhere goes to `/login?next=`; a restricted session's `403 second_factor_required` goes to
  // `/enrol?next=`. The pages before sign-in handle their own. A `401` means the session ended, so the next
  // person in this tab gets their own first-run redirect (AO1-7), as after a sign-out; a second factor is still
  // the same person.
  const leaveFor = (href: (here: string) => string, ended: boolean) => () => {
    if (page.route.id?.startsWith("/(public)")) return;
    if (ended) forgetSetupRedirects();
    queryClient.clear();
    void goto(href(page.url.pathname + page.url.search), { replaceState: true });
  };
  const queryClient = makeQueryClient(leaveFor(loginHref, true), leaveFor(enrolHref, false));

  beforeNavigate(({ to }) => setOpening(to?.url.href));
  afterNavigate(() => {
    setOpening(undefined);
    // An error page is not a load that worked: the one reload stays used, so a chunk still missing does not loop.
    if (!page.error) chunkLoaded(location.href);
  });
</script>

<QueryClientProvider client={queryClient}>
  {@render children()}
</QueryClientProvider>
