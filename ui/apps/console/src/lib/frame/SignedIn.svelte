<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Around every page for a signed-in person, mounted once for all of them (the root layout). None is there before the
     server has said whose it is: nothing is shown or typed that nobody can be asked about later. Each can show something of
     one person's only once (a new token, recovery codes, a link), so after each return to the tab, and each sign-in or
     sign-out in another one, the pages are covered until the server says that it is still the same person
     (`SameOne.svelte`). For another one the page is loaded anew: nothing that was typed, shown or read for the one
     before stays. -->
<script module lang="ts">
  /** Whose pages these were last, in this tab. */
  let shownTo = $state<string>();
</script>

<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { needsSecondFactor } from "#lib/frame-query.ts";
  import { meQuery } from "#lib/session.ts";
  import { reloadForOther } from "#lib/session-over.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import SameOne from "./SameOne.svelte";

  let { children }: { children: Snippet } = $props();
  const me = createQuery(() => meQuery());
  const other = $derived(!!me.data && !!shownTo && me.data.id !== shownTo);
  /** The pages stay once they are there, also while they are left and nothing is held any more. */
  let shown = $state(false);
  /** Nobody is known. After these two refusals another page is on its way. */
  const unread = $derived(
    !(me.error instanceof ApiError && me.error.status === 401) && !needsSecondFactor(me.error) && me.error,
  );
  // Before the pages go: one that saves as it is left must not do it in the next person's name.
  $effect.pre(() => {
    if (other) reloadForOther();
    if (!me.data) return;
    shownTo ??= me.data.id;
    shown = true;
  });
</script>

{#if !other && (me.data || shown)}
  {@render children()}
{:else}
  <main class="k-page" id="main">
    {#if unread}
      <ErrorState error={unread} onRetry={() => void me.refetch()} />
    {:else}
      <Loading />
    {/if}
  </main>
{/if}
{#if !other}<SameOne id={shownTo} />{/if}
