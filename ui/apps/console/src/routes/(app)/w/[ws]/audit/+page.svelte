<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Audit: who did what in this workspace (K6). The address holds the search, so a link shows the same one. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { membersQuery } from "#lib/access/model.ts";
  import { workspacePage } from "#lib/audit/queries.ts";
  import Trail from "#lib/audit/Trail.svelte";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { meQuery } from "#lib/session.ts";

  const ws = $derived(page.params.ws ?? "");
  const me = createQuery(() => meQuery());
  // Only for the names the Person field offers: the search works without them.
  const members = createQuery(() => membersQuery(ws));

  const self = $derived(me.data && { id: me.data.id, name: me.data.name });
  const people = $derived(
    (members.data ?? [])
      .map((p) => ({ id: p.principal.id, name: p.name }))
      .filter((p) => p.id !== self?.id && /^(usr|sp)_/.test(p.id))
      .sort((a, b) => a.name.localeCompare(b.name)),
  );
</script>

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>

<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro({ ws })}</p>
    </div>
  </div>
  {#key ws}
    <Trail
      scope={ws}
      read={workspacePage(ws)}
      search={page.url.search}
      {people}
      me={self}
      onnavigate={(search) =>
        // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
        void goto(resolve("/(app)/w/[ws]/audit", { ws }) + search, { reset: false })}
    />
  {/key}
</div>
