<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One area's frame and its stream (TA5.10): a workspace's `/api/v1/w/{ws}/events`, the
     organization's `/api/v1/org/events` or the person's `/api/v1/me/events`. Mounted per area (the layouts key a
     workspace by name), so changing area closes the old stream. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- loginHref (nav.ts) resolves /login and adds `next` */
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, type Snippet } from "svelte";
  import { Live, setLive } from "#lib/api/live.svelte.ts";
  import { loginHref } from "#lib/nav.ts";
  import { forgetSetupRedirects } from "#lib/prefs.ts";
  import Frame from "./Frame.svelte";
  import { type Area, streamOf } from "./menu";

  let { area, head, children }: { area: Area; head?: Snippet; children: Snippet } = $props();
  const client = useQueryClient();
  // The frame is remounted for another area, so the first value of `area` is the one this stream is for.
  // svelte-ignore state_referenced_locally
  const stream = streamOf(area);
  const live = new Live(client, stream.path, stream.keyRoot, () => {
    forgetSetupRedirects();
    client.clear();
    void goto(loginHref(page.url.pathname + page.url.search));
  });
  setLive(live);
  onDestroy(() => live.destroy());
</script>

<Frame {area} {live} {head}>{@render children()}</Frame>
