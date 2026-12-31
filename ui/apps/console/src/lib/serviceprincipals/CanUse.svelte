<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a service account or an AI agent can use: the way to its access, one row for each workspace. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/accountpage.ts";
  import { inBoth, placesOf } from "#lib/people/places.ts";
  import { personQuery } from "#lib/people/state.ts";
  import { meQuery } from "#lib/session.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { servicePrincipalRolesQuery } from "./roles.ts";

  let {
    who,
    ongiven,
  }: { who: { id: string; name: string; kind: "service_principal" | "agent" }; ongiven: (text: string) => void } =
    $props();

  const giveWindow = () => import("#lib/people/GiveWindow.svelte");
  const id = $props.id();
  const several = $derived(severalWorkspaces() === true);
  const roles = createQuery(() => servicePrincipalRolesQuery(who.id));
  const places = $derived((roles.data ?? []).map((r) => r.workspace));
  const me = createQuery(meQuery);
  const mine = createQuery(() => ({ ...personQuery(me.data?.id ?? ""), enabled: me.data !== undefined }));
  const teams = createQuery(() => teamsQuery());
  // Data is given where the caller is a member too: elsewhere they find none.
  const givePlaces = $derived(mine.data && teams.data ? inBoth(places, placesOf(mine.data, teams.data)) : []);
  let giving = $state(false);
</script>

{#if roles.data}
  <section class="k-part" aria-labelledby="{id}-h">
    <div class="k-part-head">
      <h2 id="{id}-h">{m.canUse()}</h2>
      {#if givePlaces.length > 0}
        <button type="button" class="k-btn k-btn--ghost" onclick={() => (giving = true)}>{m.giveAccess()}</button>
      {/if}
    </div>
    <ul class="k-list k-list--facts" aria-labelledby="{id}-h">
      {#each places as p (p.id)}
        <ListRow
          icon="folder"
          name={several ? m.canUseIn({ workspace: p.name }) : m.canUseRow()}
          href={resolve("/(app)/w/[ws]/access/[principal]", { ws: p.name, principal: who.id })}
          line={m.canUseLine()}
        />
      {:else}
        <ListRow icon="folder" name={m.canUseNone()} line={m.canUseNoneLine()} />
      {/each}
    </ul>
  </section>
{/if}

{#if giving}
  <Lazy load={giveWindow}>
    {#snippet children(GiveWindow)}
      <GiveWindow
        {who}
        places={givePlaces}
        ongiven={(name, data) => ongiven(m.given({ name, data }))}
        onclose={() => (giving = false)}
      />
    {/snippet}
  </Lazy>
{/if}
