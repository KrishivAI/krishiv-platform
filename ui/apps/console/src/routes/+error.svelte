<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One error page for "no access" and "not found" (X8, TA5.4): the console never says which. Any other failure
     (a chunk that failed after its one reload, TA5.3) names the release in a quiet line under the page, never in its
     sentence, and not at all for a development build. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { version } from "$app/env";
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/frame.ts";

  const notFound = $derived(page.status === 404 || page.status === 403);
  /** Set by `hooks.client.ts`: the page's code did not load because there is no connection. */
  const offline = $derived(page.error?.message === "offline");
  const release = $derived(notFound || version.includes("dev") ? undefined : version);
</script>

<svelte:head><title>{notFound ? m.notFoundTitle() : m.errorTitle()} · {m.productName()}</title></svelte:head>
<main class="k-page" id="main">
  <h1>{notFound ? m.notFoundTitle() : m.errorTitle()}</h1>
  <p>{notFound ? m.notFoundBody() : offline ? m.errorOffline() : m.errorBody()}</p>
  <a class="k-btn" href={resolve("/")}>{m.home()}</a>
  {#if release}<p class="muted">{m.errorVersion({ release })}</p>{/if}
</main>
